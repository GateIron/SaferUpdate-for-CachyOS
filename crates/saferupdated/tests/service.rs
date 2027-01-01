// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The service as its clients see it, started by D-Bus activation on a
//! private bus, with polkit, logind and systemd played by the test.

mod bus;
#[path = "../../saferupdate-core/tests/support/mod.rs"]
mod support;

use bus::{Paths, Policy, PrivateBus, Session, System};
use roxmltree::{Document, Node, ParsingOptions};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use rustix::process::{Pid, Signal, kill_process};
use saferupdate_core::bus::{INTERFACE, NAME, PATH, SaferUpdate};
use saferupdate_core::plan::Plan;
use saferupdate_core::record::{LastRun, Outcome};
use saferupdate_core::sources::Acknowledged;
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use support::{Machine, Pkg, Sandbox, Signer, pkg};
use zbus::blocking::Connection;
use zbus::blocking::fdo::{IntrospectableProxy, PropertiesProxy};
use zbus::proxy::CacheProperties;

const CONTRACT: &str = include_str!("../../../dbus/com.gateiron.SaferUpdate1.xml");
const UNIT: &str = include_str!("../../../systemd/saferupdated.service");

struct Running {
    system: System,
    bus: PrivateBus,
    client: Connection,
    dir: tempfile::TempDir,
}

impl Running {
    /// A service that runs no operation, with polkit answering by `policy`.
    fn idle(policy: Policy) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::idle(dir.path());
        Self::start(dir, &paths, policy, &[], 60)
    }

    /// A service updating `sandbox`, with polkit allowing everything. A
    /// signed-in person has `countdown_seconds` to postpone a scheduled
    /// update.
    fn updating(sandbox: &Sandbox, countdown_seconds: u32, sessions: &[Session]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Self::paths(&dir, sandbox, countdown_seconds, "");
        Self::start(dir, &paths, Policy::Allow, sessions, 60)
    }

    /// The same, with no one signed in, run from the file `service`.
    fn updating_itself(sandbox: &Sandbox, service: PathBuf, release: &OwnRelease) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = format!("[gateiron]\nkeys = '''\n{}'''\n", release.signer.key);
        let paths = Paths {
            releases: Some(release.dir.path().to_owned()),
            service,
            ..Self::paths(&dir, sandbox, 0, &keys)
        };
        Self::start(dir, &paths, Policy::Allow, &[], 60)
    }

    fn paths(
        dir: &tempfile::TempDir,
        sandbox: &Sandbox,
        countdown_seconds: u32,
        settings: &str,
    ) -> Paths {
        let idle = Paths::idle(dir.path());
        fs::write(
            &idle.config,
            // No feed, label or phrase: nothing here is read from the web.
            format!(
                "[schedule]\ncountdown_seconds = {countdown_seconds}\n[reports.arch]\nlabels = []\n[reports.cachyos]\nphrases = []\n[news]\nfeeds = []\n{settings}"
            ),
        )
        .unwrap();
        let target = &sandbox.target;
        Paths {
            pacman_conf: target.pacman_conf.clone(),
            state_dir: target.state_dir.clone(),
            mountinfo: target.mountinfo.clone(),
            power_supplies: target.power_supplies.clone(),
            ..idle
        }
    }

    fn start(
        dir: tempfile::TempDir,
        paths: &Paths,
        policy: Policy,
        sessions: &[Session],
        idle_seconds: u64,
    ) -> Self {
        let bus = PrivateBus::start(paths, idle_seconds);
        let system = System::start(&bus, policy, sessions, &paths.units);
        let client = bus.connect();
        Self {
            system,
            bus,
            client,
            dir,
        }
    }

    fn service(&self) -> SaferUpdate<'static> {
        service_on(&self.client)
    }

    fn units(&self) -> PathBuf {
        self.dir.path().join("units")
    }

    fn command_line(&self, args: &[&str]) -> Command {
        // Cargo names only this package's programs to its tests; the
        // command line's is built beside them when the workspace is.
        let program = Path::new(env!("CARGO_BIN_EXE_saferupdated")).with_file_name("saferupdate");
        assert!(
            program.exists(),
            "the command line is built: cargo test --workspace"
        );
        let mut command = Command::new(program);
        command
            .args(args)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &self.bus.address);
        command
    }

    /// Its exit code, standard output and standard error.
    fn saferupdate(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let output = self.command_line(args).output().unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    fn wait_for_state(&self, state: &str) {
        let started = Instant::now();
        while self.service().state().unwrap() != state {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the service reaches {state}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Its properties are read afresh each time.
fn service_on(connection: &Connection) -> SaferUpdate<'static> {
    SaferUpdate::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .unwrap()
}

fn error_name<T: std::fmt::Debug>(result: zbus::Result<T>) -> String {
    match result {
        Err(zbus::Error::MethodError(name, _, _)) => name.as_str().to_owned(),
        Err(zbus::Error::FDO(error)) => zbus::DBusError::name(&*error).as_str().to_owned(),
        other => panic!("the call should fail, but gave {other:?}"),
    }
}

fn busy() -> String {
    "com.gateiron.SaferUpdate1.Error.Busy".to_owned()
}

fn editor_sandbox() -> Sandbox {
    Machine::new()
        .installed([pkg("editor", "1-1")])
        .mirror("core", [pkg("editor", "2-1")])
        .sandbox(&[None], &[])
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// --- The interface.

/// Each member of the interface as a line, sorted.
fn members(xml: &str) -> Vec<String> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).expect("well-formed XML");
    let interface = document
        .descendants()
        .find(|node| node.has_tag_name("interface") && node.attribute("name") == Some(INTERFACE))
        .expect("the interface is described");
    let args = |member: Node<'_, '_>, default: &str| -> String {
        member
            .children()
            .filter(|node| node.has_tag_name("arg"))
            .map(|arg| {
                format!(
                    "{} {} {}",
                    arg.attribute("direction").unwrap_or(default),
                    arg.attribute("type").unwrap_or_default(),
                    arg.attribute("name").unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut members: Vec<String> = interface
        .children()
        .filter(Node::is_element)
        .map(|member| {
            let name = member.attribute("name").unwrap_or_default();
            match member.tag_name().name() {
                "method" => format!("method {name}({})", args(member, "in")),
                // A signal's arguments go out, whatever they say.
                "signal" => format!("signal {name}({})", args(member, "out")),
                "property" => format!(
                    "property {name} {} {} emits {}",
                    member.attribute("type").unwrap_or_default(),
                    member.attribute("access").unwrap_or_default(),
                    member
                        .children()
                        .find(|node| {
                            node.attribute("name")
                                == Some("org.freedesktop.DBus.Property.EmitsChangedSignal")
                        })
                        .and_then(|node| node.attribute("value"))
                        .unwrap_or("true")
                ),
                other => format!("{other} {name}"),
            }
        })
        .collect();
    members.sort();
    members
}

/// The hooks of lib32-fontconfig and others run 32-bit programs, which systemd
/// has the kernel kill where only native system calls are allowed.
#[test]
fn a_package_can_run_32_bit_programs_as_it_installs() {
    assert!(!UNIT.contains("\nSystemCallArchitectures="));
}

#[test]
fn the_service_is_activated_and_its_interface_is_the_contract() {
    let running = Running::idle(Policy::Deny);

    let introspected = IntrospectableProxy::builder(&running.client)
        .destination(NAME)
        .unwrap()
        .path(PATH)
        .unwrap()
        .build()
        .unwrap()
        .introspect()
        .expect("D-Bus starts the service");

    assert_eq!(members(&introspected), members(CONTRACT));
}

#[test]
fn a_restart_is_needed_only_for_what_installed_since_boot() {
    // The sandbox's packages carry no install date, as if all were there
    // before the machine started.
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[]);

    let all = PropertiesProxy::builder(&running.client)
        .destination(NAME)
        .unwrap()
        .path(PATH)
        .unwrap()
        .build()
        .unwrap()
        .get_all(INTERFACE.try_into().unwrap())
        .unwrap();

    assert_eq!(
        all["RestartNeeded"],
        zbus::zvariant::OwnedValue::from(false)
    );
}

#[test]
fn a_boot_package_installed_since_boot_needs_a_restart() {
    let now = i64::try_from(now()).unwrap();
    let sandbox = Machine::new()
        .installed([pkg("nvidia-utils", "620.85.02-1").installed_on(now)])
        .mirror("core", [pkg("nvidia-utils", "620.85.02-1")])
        .sandbox(&[None], &[]);
    let running = Running::updating(&sandbox, 60, &[]);

    assert!(running.service().restart_needed().unwrap());
}

/// Cut off, it can answer no call: it ends, for the next call to start it
/// afresh.
#[test]
fn the_service_ends_when_cut_off_the_bus() {
    let mut running = Running::idle(Policy::Allow);
    assert_eq!(running.service().state().unwrap(), "idle");
    let pid = running.bus.service_pid().unwrap();

    running.bus.cut_off();

    let process = PathBuf::from(format!("/proc/{pid}"));
    let ended = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(100));
        !process.exists()
            || fs::read_to_string(process.join("stat")).is_ok_and(|stat| stat.contains(") Z "))
    });
    assert!(ended, "the service runs on, cut off");
}

#[test]
fn the_service_exits_once_idle() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::idle(dir.path());
    let running = Running::start(dir, &paths, Policy::Deny, &[], 1);

    running.service().state().unwrap();
    assert!(running.bus.service_pid().is_some());

    assert!(running.bus.wait_for_exit(Duration::from_secs(10)));
}

// --- Authorization.

#[test]
fn every_method_asks_polkit_for_its_own_action_about_the_caller() {
    let running = Running::idle(Policy::Deny);
    let service = running.service();
    let denied = "org.freedesktop.DBus.Error.AccessDenied";

    assert_eq!(error_name(service.check()), denied);
    assert_eq!(error_name(service.update(false)), denied);
    assert_eq!(error_name(service.update(true)), denied);
    assert_eq!(error_name(service.cancel()), denied);
    assert_eq!(error_name(service.set_schedule(true, "03:00")), denied);
    assert_eq!(error_name(service.postpone()), denied);
    assert_eq!(error_name(service.update_itself()), denied);
    assert_eq!(error_name(service.run_schedule()), denied);
    assert_eq!(error_name(service.rank_mirrors()), denied);
    assert_eq!(error_name(service.test_mirrors()), denied);
    assert_eq!(error_name(service.keep_waiting()), denied);
    assert_eq!(error_name(service.acknowledge_news(&["id"])), denied);
    assert_eq!(error_name(service.install_set_aside("[]")), denied);
    let picks = r#"[{"name": "editor", "version": "2-1"}]"#;
    assert_eq!(error_name(service.install(picks)), denied);

    let asked = running.system.asked();
    let actions: Vec<&str> = asked.iter().map(|asked| asked.action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "com.gateiron.saferupdate.check",
            "com.gateiron.saferupdate.update",
            "com.gateiron.saferupdate.install-set-aside",
            "com.gateiron.saferupdate.cancel",
            "com.gateiron.saferupdate.set-schedule",
            "com.gateiron.saferupdate.postpone",
            "com.gateiron.saferupdate.update-itself",
            "com.gateiron.saferupdate.run-schedule",
            "com.gateiron.saferupdate.rank-mirrors",
            "com.gateiron.saferupdate.test-mirrors",
            "com.gateiron.saferupdate.keep-waiting",
            "com.gateiron.saferupdate.acknowledge-news",
            "com.gateiron.saferupdate.install-set-aside",
            "com.gateiron.saferupdate.update",
        ]
    );
    let me = running.client.unique_name().unwrap().as_str().to_owned();
    for asked in &asked {
        assert_eq!(asked.subject_kind, "system-bus-name");
        assert_eq!(asked.subject_name, me);
        // Neither the timer's nor what a window does by itself asks a person.
        let interactive = ![
            "com.gateiron.saferupdate.update-itself",
            "com.gateiron.saferupdate.run-schedule",
        ]
        .contains(&asked.action.as_str());
        assert_eq!(asked.flags, u32::from(interactive), "{}", asked.action);
    }
    assert_eq!(running.system.take_systemd_calls(), Vec::<String>::new());
}

#[test]
fn a_call_that_cannot_ask_for_a_password_is_told_it_needs_one() {
    let running = Running::idle(Policy::Challenge);

    let silent = running
        .client
        .call_method(Some(NAME), PATH, Some(INTERFACE), "Check", &());

    assert_eq!(
        error_name(silent),
        "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired"
    );
    assert_eq!(
        error_name(running.service().check()),
        "org.freedesktop.DBus.Error.AccessDenied"
    );
}

#[test]
fn a_password_prompt_closed_cancels_the_call_rather_than_refuse_it() {
    let running = Running::idle(Policy::Dismissed);

    assert_eq!(
        error_name(running.service().check()),
        "com.gateiron.SaferUpdate1.Error.Cancelled"
    );
}

// --- Operations.

/// The window's plan in `name`, as the service keeps it for `sandbox`,
/// its news published `published`.
fn keep_plan(sandbox: &Sandbox, name: &str, published: u64) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../autotests/data")
        .join(name);
    let mut plan: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let news = plan
        .get_mut("news")
        .and_then(serde_json::Value::as_array_mut);
    for item in news.into_iter().flatten() {
        item["published"] = published.into();
    }
    fs::create_dir_all(&sandbox.target.state_dir).unwrap();
    fs::write(sandbox.target.plan(), plan.to_string()).unwrap();
}

#[test]
fn only_the_plan_s_news_is_acknowledged_and_old_news_is_forgotten() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    let path = sandbox.target.acknowledged();
    let id = "https://archlinux.org/news/example-20-requires-manual-intervention/";
    keep_plan(&sandbox, "news.plan.json", now() - 100 * 86_400);
    running.service().acknowledge_news(&[id]).unwrap();
    keep_plan(&sandbox, "news.plan.json", now());

    running
        .service()
        .acknowledge_news(&[id, "not-in-the-plan"])
        .unwrap();

    assert_eq!(
        Acknowledged::load(&path).ids(),
        BTreeSet::from([id.to_owned()]),
        "the item past its window is forgotten, and one not in the plan never kept"
    );

    let (code, shown, _) = running.saferupdate(&["acknowledge"]);
    assert_eq!(code, Some(1));
    assert!(shown.contains("Local & odd"), "{shown}");
    assert_eq!(Acknowledged::load(&path).ids().len(), 1, "only shown");

    let (code, _, error) = running.saferupdate(&["acknowledge", "--allow"]);
    assert_eq!(code, Some(0), "{error}");
    assert_eq!(Acknowledged::load(&path).ids().len(), 2);
}

/// What the kept plan set aside, as the window sends it back to install.
fn shown(sandbox: &Sandbox) -> String {
    let plan = Plan::read(&sandbox.target.plan()).unwrap();
    serde_json::to_string(&plan.set_aside()).unwrap()
}

#[test]
fn what_changed_since_it_was_shown_is_not_approved() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    keep_plan(&sandbox, "held.plan.json", now());
    let before = shown(&sandbox);
    // A check since finds example-helper changed hands again.
    let plan = fs::read_to_string(sandbox.target.plan()).unwrap();
    fs::write(
        sandbox.target.plan(),
        plan.replace("\"newcomer\"", "\"someone-else\""),
    )
    .unwrap();

    let installs = running.service().install_set_aside(&before);

    let invalid = "org.freedesktop.DBus.Error.InvalidArgs";
    match installs {
        Err(zbus::Error::MethodError(name, Some(message), _)) => {
            assert_eq!(name.as_str(), invalid);
            assert_eq!(message, "this changed since you saw it: example-helper");
        }
        other => panic!("refused as changed, but gave {other:?}"),
    }
    assert_eq!(
        error_name(running.service().install_set_aside("[]")),
        invalid
    );
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
}

#[test]
fn approval_declined_or_a_failed_password_installs_nothing() {
    for (policy, error) in [
        (
            Policy::Dismissed,
            "com.gateiron.SaferUpdate1.Error.Cancelled",
        ),
        (Policy::Deny, "org.freedesktop.DBus.Error.AccessDenied"),
    ] {
        let running = Running::idle(policy);

        let installs = running.service().install_set_aside("[]");

        assert_eq!(error_name(installs), error);
        assert_eq!(running.service().last_run().unwrap(), "", "nothing ran");
    }
}

#[test]
fn check_keeps_the_plan_and_reports_its_steps() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    let service = running.service();
    let mut steps = service.receive_step_started().unwrap();
    let mut changes = PropertiesProxy::builder(&running.client)
        .destination(NAME)
        .unwrap()
        .path(PATH)
        .unwrap()
        .build()
        .unwrap()
        .receive_properties_changed()
        .unwrap();
    assert_eq!(service.plan().unwrap(), "");

    service.check().unwrap();

    let plan: Plan = serde_json::from_str(&service.plan().unwrap()).unwrap();
    assert_eq!(support::installs(&plan, "editor").version, "2-1");
    assert_eq!(steps.next().unwrap().args().unwrap().step, "planning");
    let invalidated = changes.find_map(|change| {
        let args = change.args().unwrap();
        args.invalidated_properties()
            .contains(&"Plan")
            .then_some(())
    });
    assert!(invalidated.is_some(), "the plan is announced as changed");
    assert_eq!(service.state().unwrap(), "idle");
    assert_eq!(fs::read_dir(sandbox.path("cache")).unwrap().count(), 0);
}

#[test]
fn one_operation_runs_at_a_time_and_a_countdown_can_be_postponed() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[Session::desktop()]);
    let scheduled = {
        let connection = running.bus.connect();
        thread::spawn(move || service_on(&connection).run_schedule())
    };

    running.wait_for_state("countdown");
    let service = running.service();
    let ends = service.countdown_ends().unwrap();
    assert!(ends > now() + 30 && ends <= now() + 60, "{ends}");
    assert_eq!(error_name(service.check()), busy());
    assert_eq!(error_name(service.update(true)), busy());
    assert_eq!(error_name(service.test_mirrors()), busy());
    service.postpone().unwrap();

    assert_eq!(scheduled.join().unwrap().unwrap(), "postponed");
    assert_eq!(service.state().unwrap(), "idle");
    assert_eq!(service.countdown_ends().unwrap(), 0);
    assert_eq!(service.last_run().unwrap(), "", "nothing ran");
    assert_eq!(
        error_name(service.postpone()),
        "com.gateiron.SaferUpdate1.Error.Idle"
    );
}

/// As a window that opens asks: it is told there is nothing, not that
/// something else runs, and what runs goes on.
#[test]
fn updating_itself_never_gets_in_the_way() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[Session::desktop()]);
    assert!(!running.service().update_itself().unwrap());
    let service = running.service();
    let scheduled = thread::spawn(move || service.run_schedule());
    running.wait_for_state("countdown");

    assert!(!running.service().update_itself().unwrap());

    assert_eq!(running.service().state().unwrap(), "countdown");
    running.service().postpone().unwrap();
    assert_eq!(scheduled.join().unwrap().unwrap(), "postponed");
}

/// A release of SaferUpdate, for the service to find in place of GitHub's.
struct OwnRelease {
    dir: tempfile::TempDir,
    signer: Signer,
}

impl OwnRelease {
    const FILE: &str = "v9.9/saferupdate.pkg.tar.zst";

    fn new(package: &Pkg) -> Self {
        let release = Self {
            dir: tempfile::tempdir().unwrap(),
            signer: Signer::new(),
        };
        let built = package.build();
        fs::create_dir(release.dir.path().join("v9.9")).unwrap();
        fs::write(release.dir.path().join(Self::FILE), &built).unwrap();
        fs::write(release.signature(), release.signer.sign(&built)).unwrap();
        release
    }

    fn signature(&self) -> PathBuf {
        let file = format!("{}.signature", Self::FILE);
        self.dir.path().join(file)
    }

    /// A FIFO: reading the signature blocks until [`Self::arrive`].
    fn hold_signature(&self) {
        let signature = self.signature();
        fs::remove_file(&signature).unwrap();
        mknodat(CWD, &signature, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    }

    fn arrive(&self) {
        fs::write(self.signature(), "no signature").unwrap();
    }

    /// The same, and whoever reads the signature next is not blocked.
    fn arrive_for_good(&self) {
        let held = self.dir.path().join("held");
        fs::rename(self.signature(), &held).unwrap();
        self.arrive();
        // Open to read as well, so that it does not wait for a reader: on a
        // busy computer none may have come before the rename.
        let mut held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(held)
            .unwrap();
        held.write_all(b"no signature").unwrap();
    }
}

fn older_saferupdate() -> Sandbox {
    updating_from(pkg("saferupdate", "0.1-1"))
}

fn updating_from(saferupdate: Pkg) -> Sandbox {
    Machine::new()
        .installed([pkg("editor", "1-1"), saferupdate])
        .mirror("core", [pkg("editor", "2-1")])
        .sandbox(&[None], &["LocalFileSigLevel = Optional"])
}

#[test]
fn a_cancel_while_it_updates_itself_stops_the_scheduled_update() {
    let sandbox = older_saferupdate();
    let release = OwnRelease::new(&pkg("saferupdate", "9.9-1"));
    release.hold_signature();
    let service = env!("CARGO_BIN_EXE_saferupdated").into();
    let running = Running::updating_itself(&sandbox, service, &release);
    for by_a_person in [false, true] {
        let service = running.service();
        let ended = thread::spawn(move || {
            if by_a_person {
                service.update_itself().map(|_| String::new())
            } else {
                service.run_schedule()
            }
        });
        running.wait_for_state("updating_itself");

        running.service().cancel().unwrap();
        release.arrive();

        assert_eq!(
            error_name(ended.join().unwrap()),
            "com.gateiron.SaferUpdate1.Error.Cancelled"
        );
        assert_eq!(running.service().last_run().unwrap(), "");
        // A bad signature is not kept, nor what it was for.
        let built = pkg("saferupdate", "9.9-1").build();
        fs::write(release.dir.path().join(OwnRelease::FILE), built).unwrap();
    }
}

#[test]
fn the_scheduled_update_waits_for_a_check_to_end() {
    let sandbox = Machine::new()
        .installed([pkg("editor", "2-1"), pkg("saferupdate", "0.1-1")])
        .mirror("core", [pkg("editor", "2-1")])
        .sandbox(&[None], &["LocalFileSigLevel = Optional"]);
    let release = OwnRelease::new(&pkg("saferupdate", "9.9-1"));
    release.hold_signature();
    let service = env!("CARGO_BIN_EXE_saferupdated").into();
    let running = Running::updating_itself(&sandbox, service, &release);
    let service = running.service();
    let checked = thread::spawn(move || service.check());
    running.wait_for_state("checking");

    let service = running.service();
    let scheduled = thread::spawn(move || service.run_schedule());
    // The scheduled update must find the check running.
    thread::sleep(Duration::from_millis(500));
    release.arrive_for_good();

    checked.join().unwrap().unwrap();
    assert_eq!(scheduled.join().unwrap().unwrap(), "nothing_to_install");
}

#[test]
fn the_scheduled_update_waits_for_a_check_begun_as_it_looks_for_a_newer_saferupdate() {
    let sandbox = Machine::new()
        .installed([pkg("editor", "2-1"), pkg("saferupdate", "0.1-1")])
        .mirror("core", [pkg("editor", "2-1")])
        .sandbox(&[None], &["LocalFileSigLevel = Optional"]);
    let release = OwnRelease::new(&pkg("saferupdate", "9.9-1"));
    release.hold_signature();
    // The look reads this, and a check does not.
    let mountinfo = &sandbox.target.mountinfo;
    let mounts = fs::read(mountinfo).unwrap();
    fs::remove_file(mountinfo).unwrap();
    mknodat(CWD, mountinfo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    let service = env!("CARGO_BIN_EXE_saferupdated").into();
    let running = Running::updating_itself(&sandbox, service, &release);

    let service = running.service();
    let scheduled = thread::spawn(move || service.run_schedule());
    // Opens once the look does.
    let mut looking = fs::OpenOptions::new().write(true).open(mountinfo).unwrap();
    let service = running.service();
    let checked = thread::spawn(move || service.check());
    running.wait_for_state("checking");
    fs::remove_file(mountinfo).unwrap();
    fs::write(mountinfo, &mounts).unwrap();
    looking.write_all(&mounts).unwrap();
    drop(looking);
    // The scheduled update must find the check running.
    thread::sleep(Duration::from_millis(500));
    release.arrive_for_good();

    checked.join().unwrap().unwrap();
    assert_eq!(scheduled.join().unwrap().unwrap(), "nothing_to_install");
}

#[test]
fn a_cancel_while_it_updates_itself_stops_the_command_line_too() {
    for (by_signal, code) in [(true, 130), (false, 1)] {
        let sandbox = older_saferupdate();
        let release = OwnRelease::new(&pkg("saferupdate", "9.9-1"));
        release.hold_signature();
        let service = env!("CARGO_BIN_EXE_saferupdated").into();
        let running = Running::updating_itself(&sandbox, service, &release);
        let command_line = running
            .command_line(&["update"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        running.wait_for_state("updating_itself");

        if by_signal {
            let pid = Pid::from_raw(i32::try_from(command_line.id()).unwrap()).unwrap();
            kill_process(pid, Signal::INT).unwrap();
            // The command line must send its cancel before the release
            // arrives.
            thread::sleep(Duration::from_millis(500));
        } else {
            running.service().cancel().unwrap();
        }
        release.arrive();
        let output = command_line.wait_with_output().unwrap();

        let err = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(code), "{err}");
        assert_eq!(running.service().last_run().unwrap(), "");
    }
}

/// The service, its file replaced by the release's, ends, and the next call
/// starts the new build, which does the rest.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn it_updates_itself_and_the_new_build_does_the_rest() {
    const SERVICE: &str = "usr/lib/saferupdate/saferupdated";
    assert_in_throwaway_container();
    for args in [&["update"][..], &["schedule", "run"]] {
        let program = fs::read(env!("CARGO_BIN_EXE_saferupdated")).unwrap();
        let sandbox = updating_from(pkg("saferupdate", "0.1-1").file(SERVICE, program.clone()));
        let service = sandbox.root().join(SERVICE);
        fs::create_dir_all(service.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_saferupdated"), &service).unwrap();
        let release = OwnRelease::new(&pkg("saferupdate", "9.9-1").file(SERVICE, program));
        let running = Running::updating_itself(&sandbox, service, &release);
        fs::write(sandbox.target.plan(), "{}").unwrap();
        let before = running.service().state().map(|_| running.bus.service_pid());

        let (status, said, err) = running.saferupdate(args);

        assert_eq!(status, Some(0), "{args:?}: {err}");
        assert!(err.contains("SaferUpdate updated itself first.\n"), "{err}");
        assert!(
            said.contains("pdated") || said.contains("nstalled"),
            "{said}"
        );
        assert_eq!(sandbox.installed("saferupdate").as_deref(), Some("9.9-1"));
        assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
        assert_ne!(before.unwrap(), running.bus.service_pid(), "{args:?}");
        let log = sandbox.alpm_log();
        let at = |what: &str| log.iter().position(|line| line.contains(what));
        assert!(
            at("upgraded saferupdate") < at("upgraded editor"),
            "{log:?}"
        );
    }
}

#[test]
fn a_countdown_cancelled_stops_the_scheduled_update() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[Session::desktop()]);
    let scheduled = {
        let connection = running.bus.connect();
        thread::spawn(move || service_on(&connection).run_schedule())
    };

    running.wait_for_state("countdown");
    running.service().cancel().unwrap();

    assert_eq!(
        error_name(scheduled.join().unwrap()),
        "com.gateiron.SaferUpdate1.Error.Cancelled"
    );
    assert_eq!(running.service().last_run().unwrap(), "");
}

#[test]
fn the_third_night_without_a_plan_is_recorded_as_a_failure() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 0, &[]);
    let service = running.service();
    service.check().unwrap();
    let conf = &sandbox.target.pacman_conf;
    let gone = "\n[gone]\nSigLevel = Never\nServer = file:///nowhere\n";
    let as_it_was = fs::read_to_string(conf).unwrap();
    fs::write(conf, format!("{as_it_was}{gone}")).unwrap();
    let path = sandbox.target.unplanned();
    let a_day_passes = || {
        let mut count: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        count["at"] = (count["at"].as_i64().unwrap() - 86_400).into();
        fs::write(&path, count.to_string()).unwrap();
    };

    for night in 1..=3 {
        service.run_schedule().unwrap_err();
        service.check().unwrap_err();
        let run = service.last_run().unwrap();
        assert_eq!(!run.is_empty(), night == 3, "night {night}: {run}");
        a_day_passes();
    }
    let run: LastRun = serde_json::from_str(&service.last_run().unwrap()).unwrap();
    assert_eq!(run.outcome, Outcome::Failed);
    assert!(run.errors[0].contains("on 3 days"), "{:?}", run.errors);

    fs::write(conf, as_it_was).unwrap();
    service.check().unwrap();
    assert!(!path.exists());
}

#[test]
fn with_nobody_signed_in_the_scheduled_update_starts_at_once() {
    let sandbox = editor_sandbox();
    // A battery too low refuses the update before it downloads, which
    // shows it started, here and without root.
    let battery = sandbox.target.power_supplies.join("BAT0");
    fs::create_dir_all(&battery).unwrap();
    fs::write(battery.join("type"), "Battery\n").unwrap();
    fs::write(battery.join("capacity"), "12\n").unwrap();
    let running = Running::updating(&sandbox, 60, &[Session::greeter()]);
    let started = Instant::now();

    let refused = running.service().run_schedule();

    assert_eq!(
        error_name(refused),
        "com.gateiron.SaferUpdate1.Error.Refused"
    );
    assert!(started.elapsed() < Duration::from_secs(30), "no countdown");
    let record: LastRun = serde_json::from_str(&running.service().last_run().unwrap()).unwrap();
    assert_eq!(record.outcome, Outcome::Refused);
}

#[test]
fn a_night_made_up_too_soon_after_the_last_update_is_not_due() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[]);
    let service = running.service();
    // Set for a time that has just passed by more than the two hours a
    // start may be late.
    let set_for = jiff::ZonedDateTime::now()
        .checked_sub(jiff::SignedDuration::from_hours(3))
        .unwrap();
    service
        .set_schedule(
            true,
            &format!("{:02}:{:02}", set_for.hour(), set_for.minute()),
        )
        .unwrap();
    fs::create_dir_all(&sandbox.target.state_dir).unwrap();
    fs::write(
        sandbox.target.last_run(),
        format!(
            "{{\"format_version\":1,\"started\":{t},\"finished\":{t},\"outcome\":\"installed\",\
             \"installed\":[],\"removed\":[],\"held\":[],\"archived\":[],\"errors\":[],\
             \"restart\":false}}",
            t = now() - 86_400
        ),
    )
    .unwrap();

    assert_eq!(service.run_schedule().unwrap(), "not_due");
    assert_eq!(service.plan().unwrap(), "", "it did not even plan");
}

// --- The schedule.

#[test]
fn the_schedule_is_kept_in_the_timer_s_drop_in_and_the_timer_follows() {
    let running = Running::idle(Policy::Allow);
    let service = running.service();
    let units = running.units();
    assert!(!service.schedule_enabled().unwrap());
    assert_eq!(service.schedule_time().unwrap(), "03:00");

    service.set_schedule(true, "04:30").unwrap();

    assert_eq!(
        fs::read_to_string(units.join("saferupdate-update.timer.d/schedule.conf")).unwrap(),
        "# Written by SaferUpdate: change it with  saferupdate schedule on HH:MM\n\
         [Timer]\nOnCalendar=\nOnCalendar=*-*-* 04:30\n"
    );
    assert_eq!(
        running.system.take_systemd_calls(),
        [
            "EnableUnitFiles saferupdate-update.timer",
            "Reload",
            "RestartUnit saferupdate-update.timer replace",
        ]
    );
    assert!(service.schedule_enabled().unwrap());
    assert_eq!(service.schedule_time().unwrap(), "04:30");

    service.set_schedule(false, "04:30").unwrap();

    assert_eq!(
        running.system.take_systemd_calls(),
        [
            "DisableUnitFiles saferupdate-update.timer",
            "Reload",
            "StopUnit saferupdate-update.timer replace",
        ]
    );
    assert!(!service.schedule_enabled().unwrap());
    assert_eq!(
        service.schedule_time().unwrap(),
        "04:30",
        "off keeps the time"
    );

    assert_eq!(
        error_name(service.set_schedule(true, "4:30")),
        "org.freedesktop.DBus.Error.InvalidArgs"
    );
    assert_eq!(running.system.take_systemd_calls(), Vec::<String>::new());
}

// --- The command line.

#[test]
fn the_command_line_checks_and_shows_the_plan() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);

    assert_eq!(
        running.saferupdate(&["plan"]),
        (
            Some(1),
            String::new(),
            "saferupdate: Not checked for updates yet. Run  saferupdate check\n".to_owned()
        )
    );

    // Its progress goes to standard error as it comes, and may not all
    // arrive before it exits.
    let (code, out, err) = running.saferupdate(&["check"]);
    assert_eq!(
        (code, out.as_str()),
        (Some(0), "editor 1-1 -> 2-1\n"),
        "{err}"
    );

    let (code, out, err) = running.saferupdate(&["plan", "--json"]);
    assert_eq!((code, err.as_str()), (Some(0), ""));
    let kept = fs::read_to_string(sandbox.target.state_dir.join("plan.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::from_str::<serde_json::Value>(&kept).unwrap()
    );
}

/// They never fall back to the shipped rules, and a fix counts at the next
/// call, with the service still running.
#[test]
fn invalid_settings_pause_updates_until_they_are_put_right() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    let config = running.dir.path().join("saferupdate.conf");
    let valid = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{valid}[boot]\nwait_days = -1\n")).unwrap();
    let service = running.service();

    let problem = service.settings_problem().unwrap();
    let refused = service.check();
    let scheduled = service.run_schedule();
    let record: LastRun = serde_json::from_str(&service.last_run().unwrap()).unwrap();
    let (code, _, said) = running.saferupdate(&["update"]);
    fs::write(&config, valid).unwrap();
    let (fixed, out, err) = running.saferupdate(&["check"]);

    let start = format!(
        "Invalid settings prevented our updates. The config is at {} if you intended manual \
         edits. ([boot] wait_days: ",
        config.display()
    );
    assert!(problem.starts_with(&start), "{problem}");
    match refused {
        Err(zbus::Error::MethodError(name, message, _)) => {
            assert_eq!(name.as_str(), "com.gateiron.SaferUpdate1.Error.Refused");
            assert_eq!(message.as_deref(), Some(problem.as_str()));
        }
        other => panic!("the check should be refused, but gave {other:?}"),
    }
    assert_eq!(
        error_name(scheduled),
        "com.gateiron.SaferUpdate1.Error.Refused"
    );
    assert_eq!(
        (record.outcome, record.errors),
        (Outcome::Refused, vec![problem.clone()]),
        "the last run says why nothing installed"
    );
    assert_eq!(code, Some(1));
    assert!(said.contains(&problem), "{said}");
    assert_eq!(
        (fixed, out.as_str()),
        (Some(0), "editor 1-1 -> 2-1\n"),
        "{err}"
    );
    assert_eq!(service.settings_problem().unwrap(), "");
}

#[test]
fn invalid_settings_are_set_aside_when_asked() {
    let running = Running::idle(Policy::Allow);
    let config = running.dir.path().join("saferupdate.conf");
    fs::write(&config, "[boot]\nwait_days = -1\n").unwrap();
    let service = running.service();
    let problem = service.settings_problem().unwrap();

    service.revert_settings().unwrap();

    assert_ne!(problem, "");
    assert_eq!(service.settings_problem().unwrap(), "");
    assert!(!config.exists());
    assert_eq!(
        fs::read_to_string(running.dir.path().join("saferupdate.conf.old")).unwrap(),
        "[boot]\nwait_days = -1\n",
        "what someone wrote is kept"
    );
}

#[test]
fn a_wait_is_set_in_the_settings_and_told() {
    let running = Running::idle(Policy::Allow);
    let config = running.dir.path().join("saferupdate.conf");
    fs::write(&config, "[news]\nrecent_days = 9\n").unwrap();
    let service = running.service();
    let desktop = || {
        let waits: serde_json::Value = serde_json::from_str(&service.waits().unwrap()).unwrap();
        waits[2].clone()
    };
    let told = |days: u32| {
        serde_json::json!({
            "name": "desktop", "days": days, "recommended": 7, "least": 1, "most": 60,
        })
    };

    assert_eq!(desktop(), told(7));
    service.set_waits(r#"{"desktop": 10}"#).unwrap();
    assert_eq!(desktop(), told(10));
    let too_long = service.set_waits(r#"{"desktop": 61}"#);

    assert_eq!(
        error_name(too_long),
        "org.freedesktop.DBus.Error.InvalidArgs"
    );
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "[news]\nrecent_days = 9\n\n[releases]\nseries_wait_days = 10\nfoundation_wait_days = 7\n"
    );
}

#[test]
fn the_command_line_turns_the_schedule_on_and_off() {
    let running = Running::idle(Policy::Allow);
    let said = |out: &str| (Some(0), out.to_owned(), String::new());

    assert_eq!(
        running.saferupdate(&["schedule", "on", "04:30"]),
        said("Updating automatically every night at 04:30.\n")
    );
    assert_eq!(
        running.saferupdate(&["schedule"]),
        said("Updating automatically every night at 04:30.\n")
    );
    assert_eq!(
        running.saferupdate(&["schedule", "off"]),
        said("Automatic updates are off.\n")
    );
    assert_eq!(
        running.saferupdate(&["schedule"]),
        said("Automatic updates are off. When on, they run every night at 04:30.\n")
    );
    assert_eq!(
        running.saferupdate(&["schedule", "on", "4:30"]),
        (
            Some(1),
            String::new(),
            "saferupdate: Not done: \"4:30\" is not a time as HH:MM.\n".to_owned()
        )
    );
}

#[test]
fn the_command_line_approves_only_what_was_set_aside() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    let nothing = (
        Some(0),
        "Nothing is held for your approval.\n".to_owned(),
        String::new(),
    );

    assert_eq!(
        running.saferupdate(&["approve"]),
        nothing,
        "no plan or record yet"
    );
    keep_plan(&sandbox, "held.plan.json", now());
    assert_eq!(
        running.saferupdate(&["approve", "example-helper", "example-tool"]),
        (
            Some(1),
            String::new(),
            "saferupdate: Not held for your approval: example-tool\n".to_owned()
        ),
        "never a part of what was named"
    );
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
}

#[test]
fn ctrl_c_stops_the_operation_and_the_command_line_exits_as_a_shell_expects() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[Session::desktop()]);
    let command_line = running
        .command_line(&["schedule", "run"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    running.wait_for_state("countdown");

    let pid = Pid::from_raw(i32::try_from(command_line.id()).unwrap()).unwrap();
    kill_process(pid, Signal::INT).unwrap();
    let output = command_line.wait_with_output().unwrap();

    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(130), "{err}");
    assert_eq!(output.stdout, b"");
    assert!(
        err.contains("Stopping. If packages are installing, the update will finish.\n"),
        "{err}"
    );
    assert!(err.ends_with("saferupdate: Cancelled.\n"), "{err}");
    running.wait_for_state("idle");
}

#[test]
fn ctrl_c_at_the_question_leaves_what_another_runs() {
    let sandbox = Machine::new()
        .installed([pkg("player", "1-1").depends("codec"), pkg("codec", "1-1")])
        .mirror("core", [pkg("player", "2-1").conflicts("codec")])
        .sandbox(&[None], &[]);
    let running = Running::updating(&sandbox, 60, &[Session::desktop()]);
    let program = running.command_line(&[]).get_program().to_owned();
    // It asks on a terminal only.
    let mut terminal = Command::new("script")
        .args(["--quiet", "--return", "--flush", "--log-out", "/dev/null"])
        .arg("--command")
        .arg(format!("{} update", program.display()))
        .env("DBUS_SYSTEM_BUS_ADDRESS", &running.bus.address)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    let mut output = terminal.stdout.take().unwrap();
    while !said.ends_with(b"[y/N] ") {
        let mut byte = [0];
        output.read_exact(&mut byte).unwrap();
        said.extend(byte);
    }

    let mut keys = terminal.stdin.take().unwrap();
    keys.write_all(b"\x03").unwrap();
    let pressed = Instant::now();
    let service = running.service();
    while pressed.elapsed() < Duration::from_secs(2) {
        service.check().unwrap();
    }

    let ended = terminal.try_wait().unwrap().map(|status| status.code());
    // Left open, it holds the terminal until the test ends.
    drop(keys);
    assert_eq!(ended, Some(Some(130)));
}

#[test]
fn an_update_polkit_refuses_tells_the_person_how_to_be_allowed() {
    let running = Running::idle(Policy::Deny);

    assert_eq!(
        running.saferupdate(&["update"]),
        (
            Some(1),
            String::new(),
            "saferupdate: This needs an administrator's password. Run it with sudo, or in a \
             desktop session that can ask for the password.\n"
                .to_owned()
        )
    );
    let asked = running.system.asked();
    let actions: Vec<&str> = asked.iter().map(|asked| asked.action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "com.gateiron.saferupdate.update-itself",
            "com.gateiron.saferupdate.update"
        ]
    );
}

// --- The bus policy, as shipped.

/// A call on the bus as the user nobody: whether it succeeded, and what was
/// printed.
fn as_nobody(running: &Running, args: &[&str]) -> (bool, String) {
    let output = Command::new("dbus-send")
        .uid(65_534)
        .gid(65_534)
        // As the system bus: with --address, it would not say Hello.
        .env("DBUS_SYSTEM_BUS_ADDRESS", &running.bus.address)
        .args(["--system", "--print-reply"])
        .args(args)
        .output()
        .expect("dbus-send runs");
    let said = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    (output.status.success(), said.into_owned())
}

#[test]
#[ignore = "calls as another user, so needs root: run in a container"]
fn others_may_call_and_read_but_neither_own_the_name_nor_set_a_property() {
    let running = Running::idle(Policy::Allow);
    assert_eq!(running.service().state().unwrap(), "idle");
    let properties = "org.freedesktop.DBus.Properties";

    let (read, said) = as_nobody(
        &running,
        &[
            &format!("--dest={NAME}"),
            PATH,
            &format!("{properties}.Get"),
            &format!("string:{INTERFACE}"),
            "string:State",
        ],
    );
    assert!(read && said.contains("\"idle\""), "{said}");

    let (called, said) = as_nobody(
        &running,
        &[
            &format!("--dest={NAME}"),
            PATH,
            &format!("{INTERFACE}.Cancel"),
        ],
    );
    assert!(
        !called && said.contains("com.gateiron.SaferUpdate1.Error.Idle"),
        "the call reaches the service: {said}"
    );

    let (set, said) = as_nobody(
        &running,
        &[
            &format!("--dest={NAME}"),
            PATH,
            &format!("{properties}.Set"),
            &format!("string:{INTERFACE}"),
            "string:ScheduleTime",
            "variant:string:04:00",
        ],
    );
    assert!(
        !set && said.contains("org.freedesktop.DBus.Error.AccessDenied"),
        "{said}"
    );

    let (owned, said) = as_nobody(
        &running,
        &[
            "--dest=org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.RequestName",
            &format!("string:{NAME}"),
            "uint32:0",
        ],
    );
    assert!(
        !owned && said.contains("org.freedesktop.DBus.Error.AccessDenied"),
        "{said}"
    );
}

// --- End to end, installing.

fn assert_in_throwaway_container() {
    let container = Path::new("/run/.containerenv").exists() || Path::new("/.dockerenv").exists();
    assert!(
        container && rustix::process::geteuid().is_root(),
        "this test installs packages, as root in a throwaway container only"
    );
}

/// One picked update of the plan kept for `sandbox`, as the window sends it.
fn picked(sandbox: &Sandbox, name: &str) -> serde_json::Value {
    let plan = Plan::read(&sandbox.target.plan()).unwrap();
    let held = plan.approvable().into_iter().find(|held| held.name == name);
    let held = held.unwrap_or_else(|| panic!("{name} waits for approval"));
    serde_json::json!({"name": held.name, "version": held.version, "reasons": [held.reason]})
}

#[test]
fn only_picks_that_are_all_validated_install_as_the_night_does() {
    let sandbox = editor_sandbox();
    keep_plan(&sandbox, "held.plan.json", now());
    let running = Running::idle(Policy::Deny);
    let ordinary = serde_json::json!({"name": "editor", "version": "2-1"});
    let waits = picked(&sandbox, "example-helper");
    let provided = serde_json::json!({"name": "synth", "version": "2-1", "provider": "jack2"});
    let too_new = serde_json::json!({
        "name": "linux-cachyos",
        "version": "7.3.9-1",
        "reasons": [{"kind": "new_boot_build", "qualifies": 1_798_968_600}],
    });

    for picks in [
        vec![ordinary.clone()],
        vec![ordinary, waits],
        vec![too_new],
        vec![provided],
    ] {
        let picks = serde_json::Value::from(picks).to_string();
        assert!(running.service().install(&picks).is_err());
    }
    assert!(running.service().install("[]").is_err());

    let asked = running.system.asked();
    let asked: Vec<&str> = asked.iter().map(|asked| asked.action.as_str()).collect();
    assert_eq!(
        asked,
        [
            "com.gateiron.saferupdate.update",
            "com.gateiron.saferupdate.install-set-aside",
            "com.gateiron.saferupdate.install-set-aside",
            "com.gateiron.saferupdate.install-set-aside",
        ]
    );
}

#[test]
fn the_password_is_asked_only_for_a_removal_that_was_offered() {
    let sandbox = editor_sandbox();
    let dir = tempfile::tempdir().unwrap();
    let paths = Running::paths(&dir, &sandbox, 0, "");
    let running = Running::start(dir, &paths, Policy::Deny, &[], 60);
    keep_plan(&sandbox, "conflicts.plan.json", now());
    let mesa = serde_json::json!({"name": "mesa", "version": "1:26.4.0-1"});
    let removed = serde_json::json!({
        "name": "mesa-git",
        "version": "26.5.0_devel.r1100-1",
        "remove": true,
        "keeps": "mesa",
        "brings": {"example-loader": "1.4-1"},
    });
    let mut unlike = removed.clone();
    unlike["brings"] = serde_json::json!({});

    for removed in [removed, unlike] {
        let picks = serde_json::json!([mesa, removed]).to_string();
        assert!(running.service().install(&picks).is_err());
    }

    let asked = running.system.asked();
    let [asked] = &asked[..] else {
        panic!("only what is offered is asked for: {asked:?}");
    };
    assert_eq!(asked.action, "com.gateiron.saferupdate.install-set-aside");
}

#[test]
fn a_pick_approved_as_it_no_longer_waits_installs_nothing() {
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 30, &[]);
    keep_plan(&sandbox, "held.plan.json", now());
    let mut pick = picked(&sandbox, "example-helper");
    pick["version"] = "0-1".into();
    let provided = serde_json::json!({"name": "firefox", "version": "146.0.1-1", "provider": "x"});
    let removed = serde_json::json!({"name": "mesa", "version": "1-1", "remove": true});

    for (pick, name) in [
        (pick, "example-helper"),
        (provided, "firefox"),
        (removed, "mesa"),
    ] {
        let installs = running
            .service()
            .install(&serde_json::json!([pick]).to_string());

        match installs {
            Err(zbus::Error::MethodError(error, Some(message), _)) => {
                assert_eq!(error.as_str(), "org.freedesktop.DBus.Error.InvalidArgs");
                assert_eq!(message, format!("this changed since you saw it: {name}"));
            }
            other => panic!("refused as changed, but gave {other:?}"),
        }
    }
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn only_what_was_picked_installs() {
    assert_in_throwaway_container();
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[]);
    let service = running.service();
    service.check().unwrap();
    let install = |name: &str, version: &str| {
        let picks = serde_json::json!([{"name": name, "version": version}]);
        service.install(&picks.to_string()).unwrap();
        serde_json::from_str::<LastRun>(&service.last_run().unwrap()).unwrap()
    };

    assert_eq!(install("other", "1-1").outcome, Outcome::NothingToInstall);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(install("editor", "2-1").outcome, Outcome::Installed);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
}

/// The window's held plan sets two aside; approving them runs an update,
/// which here installs the editor.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn approving_what_was_set_aside_runs_an_update() {
    assert_in_throwaway_container();
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[]);
    keep_plan(&sandbox, "held.plan.json", now());

    running
        .service()
        .install_set_aside(&shown(&sandbox))
        .unwrap();

    let record: LastRun = serde_json::from_str(&running.service().last_run().unwrap()).unwrap();
    assert_eq!(record.outcome, Outcome::Installed);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn check_then_update_installs_and_keeps_the_record() {
    assert_in_throwaway_container();
    let sandbox = editor_sandbox();
    let running = Running::updating(&sandbox, 60, &[]);
    let service = running.service();
    assert!(!service.restart_needed().unwrap());

    service.check().unwrap();
    assert_ne!(service.plan().unwrap(), "");
    let mut packages = service.receive_package_progress().unwrap();
    service.update(false).unwrap();

    let record: LastRun = serde_json::from_str(&service.last_run().unwrap()).unwrap();
    assert_eq!(record.outcome, Outcome::Installed);
    assert_eq!(record.installed[0].name, "editor");
    assert_eq!(record.installed[0].version, "2-1");
    assert_eq!(packages.next().unwrap().args().unwrap().name, "editor");
    let left: Plan = serde_json::from_str(&service.plan().unwrap()).unwrap();
    assert!(
        !left.installs_anything(),
        "it checks again, and finds what is left"
    );
    assert!(
        !service.restart_needed().unwrap(),
        "an editor starts nothing the machine runs"
    );

    service.update(true).unwrap();
    let record: LastRun = serde_json::from_str(&service.last_run().unwrap()).unwrap();
    assert_eq!(record.outcome, Outcome::NothingToInstall);
}
