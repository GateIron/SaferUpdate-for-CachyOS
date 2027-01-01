// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The system service of SaferUpdate for CachyOS: com.gateiron.SaferUpdate1
//! on the system bus. D-Bus starts it for a call, and it exits once idle.

mod activity;
mod error;
mod lifetime;
mod logind;
mod notify;
mod polkit;
mod schedule;
mod service;

use activity::Activity;
use anyhow::{Context, Result};
use clap::Parser;
use lifetime::Lifetime;
use saferupdate_core::apply::Target;
use saferupdate_core::bus;
use saferupdate_core::rules::Rules;
use schedule::Timer;
use service::{Service, Settings};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

/// Plans and installs updates for SaferUpdate, on the system bus. Every
/// path is this machine's unless given: the others are for tests.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// pacman's configuration.
    #[arg(long, default_value = "/etc/pacman.conf")]
    pacman_conf: PathBuf,
    /// Where SaferUpdate keeps its state.
    #[arg(long, default_value = "/var/lib/saferupdate")]
    state_dir: PathBuf,
    /// Where answers from the web, and updates while they wait, are kept.
    #[arg(long, default_value = "/var/cache/saferupdate")]
    cache_dir: PathBuf,
    /// The administrator's changes to the rules.
    #[arg(long, default_value = Rules::OVERRIDES)]
    config: PathBuf,
    /// systemd's directory for the administrator's units, where the
    /// scheduled update's timer is set up.
    #[arg(long, default_value = "/etc/systemd/system")]
    units: PathBuf,
    /// The mounts the service sees, as the kernel lists them.
    #[arg(long, default_value = "/proc/self/mountinfo")]
    mountinfo: PathBuf,
    /// The power supplies, as the kernel lists them.
    #[arg(long, default_value = "/sys/class/power_supply")]
    power_supplies: PathBuf,
    /// GateIron's releases, as TAG/FILE and FILE.signature, in place of
    /// GitHub's.
    #[arg(long)]
    releases: Option<PathBuf>,
    /// The system account the updates from the AUR build as.
    #[arg(long, default_value = "saferupdate-build")]
    build_account: String,
    /// Seconds with no call before the service exits.
    #[arg(long, default_value_t = 60)]
    idle_seconds: u64,
}

fn main() -> ExitCode {
    match serve(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("saferupdated: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Serves calls until idle or asked to stop, then gives up the name, as
/// systemd's own services do: once systemd hears it is stopping, it queues
/// new calls for the next instance, and the calls already sent to this one
/// are answered before it exits.
fn serve(args: Args) -> Result<()> {
    let settings = Settings {
        target: Target {
            pacman_conf: args.pacman_conf,
            state_dir: args.state_dir,
            cache_dir: args.cache_dir,
            mountinfo: args.mountinfo,
            power_supplies: args.power_supplies,
            build_account: args.build_account,
            sandbox: true,
            aur_git: None,
            archive: None,
        },
        config: args.config,
        releases: args.releases,
        timer: Timer::new(args.units),
    };
    let lifetime = Lifetime::new();
    let activity = Activity::default();
    stop_on_signals(lifetime.clone(), activity.clone()).context("cannot handle signals")?;
    let service = Service::new(settings, lifetime.clone(), activity);
    let connection = zbus::blocking::connection::Builder::system()?
        .serve_at(bus::PATH, service)?
        .name(bus::NAME)?
        .build()
        .context("cannot serve on the system bus")?;
    stop_when_cut_off(connection.inner().clone(), lifetime.clone())
        .context("cannot watch the connection to the bus")?;
    notify::ready();
    lifetime.wait_idle(Duration::from_secs(args.idle_seconds));
    notify::stopping();
    if connection.inner().is_closed() {
        anyhow::bail!("the connection to the system bus was lost");
    }
    connection.release_name(bus::NAME)?;
    lifetime.drain(Duration::from_secs(1));
    Ok(())
}

/// Ends the service once its connection to the bus is lost, as soon as what
/// runs has ended, so that the next call starts it afresh. Until zbus 6, any
/// program on the bus can cut it off with one message (RUSTSEC-2026-0724),
/// and it would keep its name and answer no more.
fn stop_when_cut_off(connection: zbus::Connection, lifetime: Lifetime) -> std::io::Result<()> {
    thread::Builder::new()
        .name("connection".to_owned())
        .spawn(move || {
            async_io::block_on(connection.closed());
            lifetime.stop();
        })?;
    Ok(())
}

/// Stops the operation running for SIGTERM, SIGINT and SIGHUP, and the
/// service once it has ended. An install, once started, finishes first:
/// the unit gives it all the time it needs.
fn stop_on_signals(lifetime: Lifetime, activity: Activity) -> std::io::Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            for _ in signals.forever() {
                activity.stop();
                lifetime.stop();
            }
        })?;
    Ok(())
}
