// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Building the updates from the AUR with makepkg, as a system account of
//! their own.
//!
//! A PKGBUILD is a script anyone with the AUR package can change. An
//! administrator's account would give it the person's files and, through sudo,
//! root; the build account has neither. Under systemd its build also runs with
//! no view of /home, its own /tmp, the system read-only but for its own
//! directory, and no way to gain privileges.
//!
//! Everything it needs from the repositories installs before, with the rest of
//! the update, so it needs no rights to install. The service installs what it
//! built, through libalpm, once each package is checked against the plan.

pub(super) mod scripts;

use crate::Error;
use crate::apply::Cancel;
use crate::apply::tree::Tree;
use crate::foreign::is_component;
use crate::plan::{ForeignUpdate, HoldReason, Missing};
use crate::rules::BuildLimits;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Pid, Signal, kill_process_group};
use std::env::consts::ARCH;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{PermissionsExt, fchown};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const GIT: &str = "/usr/bin/git";
const GPG: &str = "/usr/bin/gpg";
const MAKEPKG: &str = "/usr/bin/makepkg";
const CURL: &str = "/usr/bin/curl";
/// What makepkg builds with as an account that is not root, from
/// base-devel.
const FAKEROOT: &str = "/usr/bin/fakeroot";
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
const SYSTEMCTL: &str = "/usr/bin/systemctl";

/// git's empty tree, which a first build's changes are shown against.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// How long the servers of the builds' sources have to say how large each is:
/// together, and each, in seconds.
const ASKING: Duration = Duration::from_secs(20);
const ANSWERING: &str = "10";

/// The largest size of a source believed, in bytes: 1 TiB.
const LARGEST_SOURCE: u64 = 1 << 40;

const POLL: Duration = Duration::from_millis(200);

/// What the sandbox keeps from a build: /home, devices, writing to the system,
/// the system bus, other processes, the kernel's settings, namespaces, unusual
/// system calls and every capability. `ProtectKernelModules` is not among them:
/// it hides /usr/lib/modules, where a module finds what it is built with, and
/// loading one is among the system calls and capabilities taken away.
const SANDBOX: &[&str] = &[
    "ProtectHome=yes",
    "PrivateTmp=yes",
    "PrivateDevices=yes",
    "ProtectSystem=strict",
    "NoNewPrivileges=yes",
    "InaccessiblePaths=-/run/dbus/system_bus_socket",
    "ProtectProc=invisible",
    "ProtectKernelTunables=yes",
    "ProtectKernelLogs=yes",
    "ProtectClock=yes",
    "ProtectControlGroups=yes",
    "RestrictNamespaces=yes",
    "SystemCallFilter=@system-service",
    "SystemCallErrorNumber=EPERM",
    "CapabilityBoundingSet=",
];

#[derive(Clone, Debug)]
pub(super) struct Builder {
    account: Account,
    /// The build account's directory, which holds a directory for each
    /// build, made afresh.
    root: PathBuf,
    /// Where builds are cloned from: `<git>/<base>.git`.
    git: String,
    /// Whether builds run in a sandbox of systemd's: always, but where there
    /// is no systemd to ask.
    sandbox: bool,
    limits: BuildLimits,
    /// When the run's builds must all have ended.
    deadline: Instant,
    cancel: Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Account {
    name: String,
    uid: u32,
    gid: u32,
}

/// A build's directory: the clone, the account's home while it builds,
/// and the packages built.
struct Place {
    dir: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    out: PathBuf,
    deadline: Instant,
    /// What the sandbox shows in place of the system's, as systemd's
    /// properties.
    mounts: Vec<String>,
}

/// What a build leaves that is deleted as it ends: one that fills the disk
/// would leave it full.
struct Leftovers(Vec<PathBuf>);

impl Drop for Leftovers {
    fn drop(&mut self) {
        for dir in &self.0 {
            match fs::remove_dir_all(dir) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    eprintln!("cannot delete {}: {error}", dir.display());
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum Build {
    /// The packages planned that it made, and the commit built.
    Made {
        packages: Vec<PathBuf>,
        commit: String,
    },
    Held(HoldReason),
}

impl Builder {
    pub(super) fn find(
        account: &str,
        root: PathBuf,
        git: &str,
        limits: BuildLimits,
        sandbox: bool,
        cancel: Cancel,
    ) -> Result<Self, Missing> {
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let account = find_account(&passwd, account).ok_or(Missing::Account)?;
        if !Path::new(GIT).is_file() {
            return Err(Missing::Git);
        }
        if !Path::new(MAKEPKG).is_file() || !Path::new(FAKEROOT).is_file() {
            return Err(Missing::BaseDevel);
        }
        Ok(Self {
            account,
            root,
            git: git.trim_end_matches('/').to_owned(),
            sandbox,
            limits,
            deadline: Instant::now() + limits.run,
            cancel,
        })
    }

    /// Fetches `update`'s build from the AUR and builds the packages
    /// `planned`, by name and version, keeping what was said in `log`. What
    /// changed since the commit `last`, or the whole build without one, goes
    /// to `changes`, read from the clone before any of the build's own code
    /// runs. With a `tree`, the build finds what is not installed yet. Just
    /// after the clone, `recheck` says why it must wait, if the AUR has changed
    /// since the plan.
    #[expect(clippy::too_many_arguments, reason = "each is one thing a build needs")]
    pub(super) fn build(
        &self,
        update: &ForeignUpdate,
        planned: &[(&str, &str)],
        last: Option<&str>,
        changes: &Path,
        log: &Path,
        tree: Option<&Tree>,
        recheck: &mut dyn FnMut() -> Option<HoldReason>,
    ) -> Result<Build, Error> {
        let failed = |source| Error::Build {
            log: log.to_owned(),
            source,
        };
        if !is_component(&update.base) || !is_component(&update.version) {
            return Err(failed(io::Error::other(format!(
                "{} {} is not a name a build can be kept under",
                update.base, update.version
            ))));
        }
        let mut output = File::options()
            .create(true)
            .append(true)
            .open(log)
            .map_err(failed)?;
        let place = Place {
            mounts: tree.map(Tree::mounts).unwrap_or_default(),
            ..self.prepare(&update.base).map_err(failed)?
        };
        let mut leftovers = Leftovers(vec![place.dir.clone()]);
        let url = format!("{}/{}.git", self.git, update.base);
        self.run(
            &place,
            &place.dir,
            GIT,
            &["clone", "--quiet", "--", &url, "repo"],
            &output,
        )
        .map_err(failed)?;
        let info = Srcinfo::read(&place.repo.join(".SRCINFO")).map_err(failed)?;
        if info.version() != update.version {
            return Ok(Build::Held(HoldReason::ChangedInAur {
                now: format!("the AUR now builds {} {}", update.name, info.version()),
            }));
        }
        if let Some(reason) = recheck() {
            return Ok(Build::Held(reason));
        }
        let commit = self
            .capture(&place, GIT, &["rev-parse", "HEAD"])
            .map_err(failed)?;
        let commit = commit.trim().to_owned();
        let from = last.unwrap_or(EMPTY_TREE);
        let diff = |from: &str| -> io::Result<()> {
            let file = File::create(changes)?;
            self.run(
                &place,
                &place.repo,
                GIT,
                &[
                    "diff",
                    "--no-color",
                    from,
                    "HEAD",
                    "--",
                    ".",
                    ":(exclude).SRCINFO",
                ],
                &file,
            )
        };
        // The commit last built is gone, as when the history was rewritten:
        // the whole build is the change.
        diff(from).or_else(|_| diff(EMPTY_TREE)).map_err(failed)?;
        // From here on the build's own code runs, and its .SRCINFO is
        // trusted only where the PKGBUILD agrees with it.
        let printed = self
            .capture(&place, MAKEPKG, &["--printsrcinfo"])
            .map_err(failed)?;
        let printed = Srcinfo::parse(&printed);
        if printed.version() != info.version() || printed.keys != info.keys {
            return Ok(Build::Held(HoldReason::SrcinfoDiffers));
        }
        for key in &info.keys {
            self.fetch_key(&place, key, &output).map_err(failed)?;
        }
        let mut args = vec!["--noconfirm", "--nocolor", "--noprogressbar"];
        if tree.is_some() {
            // pacman does not know of what the tree has.
            args.push("--nodeps");
        }
        self.run(&place, &place.repo, MAKEPKG, &args, &output)
            .map_err(failed)?;
        let mut packages = Vec::new();
        for entry in fs::read_dir(&place.out).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            let wanted = entry.file_type().is_ok_and(|kind| kind.is_file())
                && planned.iter().any(|planned| is_package(&name, *planned));
            if wanted {
                packages.push(entry.path());
            } else {
                // Not loaded: libalpm reads only what the plan installs.
                writeln!(
                    output,
                    "not installed, not planned: {}",
                    name.to_string_lossy()
                )
                .map_err(failed)?;
            }
        }
        leftovers.0 = vec![place.repo.clone(), place.home.clone()];
        Ok(Build::Made { packages, commit })
    }

    /// Bytes in the file at each of `urls`, where its server says. Anyone who
    /// can change a package in the AUR names these, so the build account
    /// asks.
    pub(super) fn ask_sizes(&self, urls: &[String]) -> io::Result<Vec<Option<u64>>> {
        // No package's directory: a name does not start with a dot.
        let place = Place {
            deadline: Instant::now() + ASKING,
            ..self.prepare(".sizes")?
        };
        let mut args = vec![
            "--disable",
            "--silent",
            "--globoff",
            "--head",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            ANSWERING,
            "--parallel",
            // All at once, so that curl ends in the time one server has: it
            // writes what they said only as it ends.
            "--parallel-immediate",
            "--parallel-max",
            "100",
            "--write-out",
            "%{urlnum} %{response_code} %header{content-length}\n",
        ];
        for url in urls {
            args.extend(["--output", "/dev/null", "--url", url]);
        }
        let mut output = tempfile::tempfile()?;
        let asked = self.run(&place, &place.home, CURL, &args, &output);
        let mut said = String::new();
        output.rewind()?;
        output.read_to_string(&mut said)?;
        // curl fails when any server does not answer; the others' answers
        // count.
        match (sizes(&said, urls.len()), asked) {
            (Some(sizes), _) => Ok(sizes),
            (None, Err(error)) => Err(error),
            (None, Ok(())) => Err(io::Error::other("curl said nothing of them")),
        }
    }

    /// Makes the build account's directory, and in it a new one for `base`.
    fn prepare(&self, base: &str) -> io::Result<Place> {
        let builds = self.root.join("builds");
        self.owned(&self.root)?;
        self.owned(&builds)?;
        let dir = builds.join(base);
        match fs::remove_dir_all(&dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let place = Place {
            repo: dir.join("repo"),
            home: dir.join("home"),
            out: dir.join("out"),
            dir,
            deadline: (Instant::now() + self.limits.build).min(self.deadline),
            mounts: Vec::new(),
        };
        for dir in [&place.dir, &place.home, &place.out] {
            self.owned(dir)?;
        }
        Ok(place)
    }

    /// Makes `dir` a directory the build account owns, in place of
    /// whatever else is there. The account owns what is in its directory,
    /// and a build could leave a link there to a file of root's, so it is
    /// changed only through the directory opened, never by its path.
    fn owned(&self, dir: &Path) -> io::Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(found) if !found.is_dir() => fs::remove_file(dir)?,
            _ => {}
        }
        match fs::create_dir(dir) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let opened = unfollowed(dir, OFlags::DIRECTORY)?;
        opened.set_permissions(fs::Permissions::from_mode(0o700))?;
        fchown(&opened, Some(self.account.uid), Some(self.account.gid))
    }

    /// Imports the key with fingerprint `key` into the build's own keyring,
    /// from the keyservers. A whole fingerprint names one key, which no
    /// keyserver can stand in for.
    fn fetch_key(&self, place: &Place, key: &str, log: &File) -> io::Result<()> {
        if key.len() != 40 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(io::Error::other(format!(
                "validpgpkeys names {key}, which is not a whole fingerprint"
            )));
        }
        self.run(
            place,
            &place.home,
            GPG,
            &["--batch", "--recv-keys", key],
            log,
        )
        .map_err(|error| io::Error::other(format!("cannot fetch the PGP key {key}: {error}")))
    }

    /// What `program` prints, run in the clone.
    fn capture(&self, place: &Place, program: &str, args: &[&str]) -> io::Result<String> {
        let mut file = tempfile::tempfile()?;
        self.run(place, &place.repo, program, args, &file)?;
        let mut text = String::new();
        file.rewind()?;
        file.read_to_string(&mut text)?;
        Ok(text)
    }

    /// Runs `program` with `args` as the build account in `cwd`, its output
    /// to `output`, until it ends, is cancelled or runs out of time.
    fn run(
        &self,
        place: &Place,
        cwd: &Path,
        program: &str,
        args: &[&str],
        output: &File,
    ) -> io::Result<()> {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        let unit = format!(
            "saferupdate-build-{}-{}",
            std::process::id(),
            RUNS.fetch_add(1, Ordering::Relaxed)
        );
        let gnupg = place.home.join(".gnupg");
        let environment: [(&str, &OsStr); 8] = [
            ("HOME", place.home.as_os_str()),
            ("USER", OsStr::new(&self.account.name)),
            ("LOGNAME", OsStr::new(&self.account.name)),
            ("PATH", OsStr::new("/usr/local/bin:/usr/bin")),
            ("LANG", OsStr::new("C.UTF-8")),
            ("GNUPGHOME", gnupg.as_os_str()),
            ("PKGDEST", place.out.as_os_str()),
            ("GIT_TERMINAL_PROMPT", OsStr::new("0")),
        ];
        let left = place.deadline.saturating_duration_since(Instant::now());
        let mut command = if self.sandbox {
            let mut command = Command::new(SYSTEMD_RUN);
            command
                .args([
                    "--quiet",
                    "--wait",
                    "--pipe",
                    "--collect",
                    "--service-type=exec",
                    // An argument may be an address an AUR package names.
                    "--expand-environment=no",
                ])
                .arg(format!("--unit={unit}"))
                .arg(format!("--uid={}", self.account.name))
                .arg(format!("--gid={}", self.account.gid))
                .arg("--working-directory")
                .arg(cwd);
            let limits = [
                format!("ReadWritePaths={}", place.dir.display()),
                format!("RuntimeMaxSec={}", left.as_secs().max(1)),
                format!("MemoryMax={}M", self.limits.memory_mib),
                format!("TasksMax={}", self.limits.tasks),
            ];
            for property in SANDBOX
                .iter()
                .map(|&property| property.to_owned())
                .chain(limits)
                .chain(place.mounts.iter().cloned())
            {
                command.arg("-p").arg(property);
            }
            for (name, value) in environment {
                let mut setting = OsString::from(format!("--setenv={name}="));
                setting.push(value);
                command.arg(setting);
            }
            command.arg("--").arg(program);
            command
        } else {
            let mut command = Command::new(program);
            command
                .uid(self.account.uid)
                .gid(self.account.gid)
                .process_group(0)
                .env_clear()
                .envs(environment)
                .current_dir(cwd);
            command
        };
        let child = command
            .args(args)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output.try_clone()?)
            .spawn()?;
        let status = self.wait(child, &unit, place.deadline)?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("{program} ended with {status}")))
        }
    }

    /// Waits for `child`, stopping it when the run is cancelled or
    /// `deadline` passes.
    fn wait(&self, mut child: Child, unit: &str, deadline: Instant) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            let late = Instant::now() > deadline;
            if late || self.cancel.is_requested() {
                if self.sandbox {
                    let _ = Command::new(SYSTEMCTL)
                        .args(["stop", &format!("{unit}.service")])
                        .status();
                } else if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                    let _ = kill_process_group(group, Signal::KILL);
                }
                let _ = child.kill();
                child.wait()?;
                return Err(io::Error::other(if late {
                    "the build ran past its time limit"
                } else {
                    "the build was cancelled"
                }));
            }
            thread::sleep(POLL);
        }
    }
}

/// The size curl `said` of each of `count` addresses: a line for each, with
/// its number, the server's answer and the size it gave. A last line cut
/// short is none. None when no line is of an address, as when curl did not
/// run.
fn sizes(said: &str, count: usize) -> Option<Vec<Option<u64>>> {
    let mut sizes = vec![None; count];
    let mut any = false;
    for line in said
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
    {
        let mut fields = line.split(' ');
        let number = fields.next().and_then(|number| number.parse().ok());
        let Some(size) = number.and_then(|number: usize| sizes.get_mut(number)) else {
            continue;
        };
        any = true;
        if fields.next() == Some("200") {
            // Some servers give a size of zero for one they do not know.
            *size = fields
                .next()
                .and_then(|size| size.parse().ok())
                .filter(|size| (1..=LARGEST_SOURCE).contains(size));
        }
    }
    any.then_some(sizes)
}

/// Whether the file `name` is the package `planned`, by name and version:
/// `<name>-<version>-<arch>.pkg.tar.<compression>`.
fn is_package(name: &OsStr, (package, version): (&str, &str)) -> bool {
    let name = name.to_string_lossy();
    name.strip_prefix(&format!("{package}-{version}-"))
        .and_then(|rest| rest.split_once(".pkg.tar"))
        .is_some_and(|(arch, compression)| {
            let compression = compression.strip_prefix('.').unwrap_or(compression);
            !arch.is_empty()
                && !arch.contains('-')
                && compression.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

/// The file at `path` opened to read, refusing a link.
fn unfollowed(path: &Path, flags: OFlags) -> io::Result<File> {
    let flags = flags | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(File::from(rustix::fs::open(path, flags, Mode::empty())?))
}

fn find_account(passwd: &str, name: &str) -> Option<Account> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [account, _, uid, gid, ..] = fields[..] else {
            return None;
        };
        (account == name).then(|| {
            Some(Account {
                name: name.to_owned(),
                uid: uid.parse().ok()?,
                gid: gid.parse().ok()?,
            })
        })?
    })
}

/// What a build's `.SRCINFO` says, as far as it matters here.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Srcinfo {
    epoch: Option<String>,
    pkgver: String,
    pkgrel: String,
    /// The fingerprints of the keys its sources are signed with.
    keys: Vec<String>,
    /// Its sources on this computer's architecture.
    pub(super) sources: Vec<String>,
}

impl Srcinfo {
    /// Reads the file at `path`, which must not be a link: the build's
    /// files are anyone's who can change it in the AUR.
    fn read(path: &Path) -> io::Result<Self> {
        let mut text = String::new();
        unfollowed(path, OFlags::empty())?.read_to_string(&mut text)?;
        Ok(Self::parse(&text))
    }

    pub(super) fn parse(text: &str) -> Self {
        let mut info = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once(" = ") else {
                continue;
            };
            match key {
                "epoch" => info.epoch = Some(value.to_owned()),
                "pkgver" => value.clone_into(&mut info.pkgver),
                "pkgrel" => value.clone_into(&mut info.pkgrel),
                "validpgpkeys" => info.keys.push(value.to_owned()),
                "source" => info.sources.push(value.to_owned()),
                key if key.strip_prefix("source_") == Some(ARCH) => {
                    info.sources.push(value.to_owned());
                }
                _ => {}
            }
        }
        info
    }

    pub(super) fn version(&self) -> String {
        match &self.epoch {
            Some(epoch) if epoch != "0" => format!("{epoch}:{}-{}", self.pkgver, self.pkgrel),
            _ => format!("{}-{}", self.pkgver, self.pkgrel),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Account, Builder, Place, Srcinfo, find_account, is_package, sizes};
    use crate::apply::Cancel;
    use crate::foreign::is_component;
    use crate::rules::BuildLimits;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::time::{Duration, Instant};

    /// A long build. It ignores SIGINT, which the tests of stopping a
    /// download send to this process's children.
    const SLEEP: &str = "trap '' INT; exec sleep 30";

    /// A builder that runs as this process's own account, outside systemd,
    /// and a build's place in `dir`.
    fn builder(dir: &tempfile::TempDir, timeout: Duration, cancel: Cancel) -> (Builder, Place) {
        let builder = Builder {
            account: Account {
                name: "test".to_owned(),
                uid: rustix::process::getuid().as_raw(),
                gid: rustix::process::getgid().as_raw(),
            },
            root: dir.path().to_owned(),
            git: String::new(),
            sandbox: false,
            limits: BuildLimits {
                build: timeout,
                run: timeout,
                memory_mib: 1024,
                tasks: 64,
            },
            deadline: Instant::now() + timeout,
            cancel,
        };
        let place = builder.prepare("app").unwrap();
        (builder, place)
    }

    #[test]
    fn a_build_past_its_time_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let log = File::create(dir.path().join("log")).unwrap();
        let (builder, place) = builder(&dir, Duration::from_secs(1), Cancel::new());
        let started = Instant::now();

        let ran = builder.run(&place, dir.path(), "/bin/sh", &["-c", SLEEP], &log);

        let error = ran.unwrap_err().to_string();
        assert!(error.contains("time limit"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_build_cancelled_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let log = File::create(dir.path().join("log")).unwrap();
        let cancel = Cancel::new();
        cancel.request();
        let (builder, place) = builder(&dir, Duration::from_secs(60), cancel);
        let started = Instant::now();

        let ran = builder.run(&place, dir.path(), "/bin/sh", &["-c", SLEEP], &log);

        assert!(ran.unwrap_err().to_string().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_link_left_in_the_build_s_directory_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let (builder, _) = builder(&dir, Duration::from_secs(60), Cancel::new());
        let builds = dir.path().join("builds");
        std::fs::remove_dir_all(&builds).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &builds).unwrap();

        builder.prepare("app").unwrap();

        assert!(std::fs::symlink_metadata(&builds).unwrap().is_dir());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_the_planned_packages_are_taken() {
        let planned = ("app", "1:2.0-1");
        let is = |name: &str| is_package(OsStr::new(name), planned);

        assert!(is("app-1:2.0-1-x86_64.pkg.tar.zst"));
        assert!(is("app-1:2.0-1-any.pkg.tar.xz"));
        assert!(!is("app-debug-1:2.0-1-x86_64.pkg.tar.zst"));
        assert!(!is("app-1:2.0-1-x86_64.pkg.tar.zst.sig"));
        assert!(!is("app-1:2.0-2-x86_64.pkg.tar.zst"));
        assert!(!is("junk.pkg.tar.zst"));
    }

    #[test]
    fn names_that_leave_their_directory_are_not_components() {
        for name in ["../victim", "..", ".", ".hidden", "a/b", ""] {
            assert!(!is_component(name), "{name}");
        }
        for name in ["app", "lib32-app", "app@git", "1:2.0_rc+1~b-3"] {
            assert!(is_component(name), "{name}");
        }
    }

    #[test]
    fn the_build_account_is_found_by_name() {
        let passwd = "root:x:0:0::/root:/bin/bash\n\
                      saferupdate-build:x:968:968:SaferUpdate builds:/var/lib/saferupdate/build:/usr/bin/nologin\n";

        assert_eq!(
            find_account(passwd, "saferupdate-build"),
            Some(Account {
                name: "saferupdate-build".to_owned(),
                uid: 968,
                gid: 968,
            })
        );
        assert_eq!(find_account(passwd, "nobody"), None);
    }

    #[test]
    fn only_a_size_a_server_gives_in_full_is_believed() {
        // As curl says it, in whatever order they answer.
        let said = "2 404 153\n0 200 5244921\n1 200 \n4 000 \n3 200 0\n9 200 1\nnonsense\n\
                    5 200 9000000000000000000\n6 200 12";

        assert_eq!(
            sizes(said, 7),
            Some(vec![Some(5_244_921), None, None, None, None, None, None])
        );
        assert_eq!(sizes("Failed to connect to the system bus\n", 2), None);
    }

    #[test]
    fn srcinfo_gives_the_sources_on_this_architecture() {
        let info = Srcinfo::parse(&format!(
            "\tsource = a.patch\n\tsource_{} = https://example.com/a\n\tsource_other = b\n",
            std::env::consts::ARCH
        ));

        assert_eq!(info.sources, ["a.patch", "https://example.com/a"]);
    }

    #[test]
    fn srcinfo_gives_the_version_and_the_keys() {
        let info = Srcinfo::parse(
            "pkgbase = tool\n\tpkgver = 2.1\n\tpkgrel = 3\n\tepoch = 1\n\
             \tvalidpgpkeys = 0123456789ABCDEF0123456789ABCDEF01234567\n\npkgname = tool\n",
        );

        assert_eq!(info.version(), "1:2.1-3");
        assert_eq!(info.keys, ["0123456789ABCDEF0123456789ABCDEF01234567"]);
        assert_eq!(Srcinfo::parse("pkgver = 2\npkgrel = 1\n").version(), "2-1");
    }

    mod tier2 {
        use super::*;

        #[test]
        fn servers_that_do_not_answer_are_asked_all_the_same() {
            let dir = tempfile::tempdir().unwrap();
            let (builder, _) = builder(&dir, Duration::from_secs(60), Cancel::new());
            // One no one listens at, and more that say nothing than curl asks at
            // once by itself.
            let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut urls = vec!["https://127.0.0.1:1/a".to_owned()];
            urls.resize(99, format!("https://{}/b", silent.local_addr().unwrap()));

            let sizes = builder.ask_sizes(&urls).unwrap();

            assert_eq!(sizes, [None; 99]);
            silent.set_nonblocking(true).unwrap();
            let asked = std::iter::from_fn(|| silent.accept().ok()).count();
            assert_eq!(asked, 98, "none waits for another");
        }
    }
}
