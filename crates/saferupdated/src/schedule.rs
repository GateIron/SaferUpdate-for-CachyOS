// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scheduled update: its timer, turned on and off through systemd, its
//! time, kept in a drop-in for the timer and nowhere else, and whether a
//! night missed is made up.

use crate::error::Error;
use async_lock::Mutex;
use jiff::civil::Time as CivilTime;
use jiff::{SignedDuration, ZonedDateTime};
use saferupdate_core::atomic;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, UNIX_EPOCH};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, proxy};

/// The timer that starts the scheduled update.
const TIMER: &str = "saferupdate-update.timer";

/// A time of day, local, to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    hour: i8,
    minute: i8,
}

impl Time {
    /// The time the update runs at unless moved.
    pub const DEFAULT: Self = Self { hour: 3, minute: 0 };
}

impl FromStr for Time {
    type Err = Error;

    /// `HH:MM`, on a 24-hour clock.
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || Error::InvalidArgs(format!("{text:?} is not a time as HH:MM"));
        let (hour, minute) = text.split_once(':').ok_or_else(invalid)?;
        let field = |field: &str, below: i8| {
            let digits = field.len() == 2 && field.bytes().all(|b| b.is_ascii_digit());
            field
                .parse::<i8>()
                .ok()
                .filter(|value| digits && (0..below).contains(value))
                .ok_or_else(invalid)
        };
        Ok(Self {
            hour: field(hour, 24)?,
            minute: field(minute, 60)?,
        })
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

/// The scheduled update's time, and when it was set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub time: Time,
    /// When the time was set, in seconds since the Unix epoch, if it was.
    set_at: Option<i64>,
}

/// How late a start may be and still count as the night's own: later, it
/// is a night made up, after the machine was off or asleep.
const ON_TIME: SignedDuration = SignedDuration::from_hours(2);

impl Setting {
    /// Whether the scheduled update should run `now`: on time, or as a
    /// night made up once the last update is `catch_up_after` old.
    /// `last_update` is when the last update ended well, in seconds since
    /// the Unix epoch, if one did.
    ///
    /// A time that had passed when it was set is not on time that day: the
    /// timer, restarted with its new time, fires at once for the time it
    /// missed, which nobody chose to run.
    pub fn due(
        &self,
        now: &ZonedDateTime,
        last_update: Option<i64>,
        catch_up_after: Duration,
    ) -> bool {
        let scheduled = now
            .with()
            .time(CivilTime::constant(self.time.hour, self.time.minute, 0, 0))
            .build()
            .and_then(|today| {
                if &today > now {
                    today.yesterday()
                } else {
                    Ok(today)
                }
            });
        let on_time = scheduled.is_ok_and(|scheduled| {
            now.duration_since(&scheduled) < ON_TIME
                && self
                    .set_at
                    .is_none_or(|set| scheduled.timestamp().as_second() >= set)
        });
        on_time
            || last_update.is_none_or(|ended| {
                let age = now.timestamp().as_second() - ended;
                u64::try_from(age).is_ok_and(|age| Duration::from_secs(age) >= catch_up_after)
            })
    }
}

/// Where the timer is set up: systemd's directory for the administrator's
/// units.
#[derive(Debug)]
pub struct Timer {
    units: PathBuf,
    /// Held while the timer is changed, which takes several calls.
    changing: Mutex<()>,
}

impl Timer {
    pub fn new(units: PathBuf) -> Self {
        Self {
            units,
            changing: Mutex::new(()),
        }
    }

    /// Whether the timer is on, as systemd at `connection` says.
    pub async fn enabled(&self, connection: &Connection) -> zbus::Result<bool> {
        let systemd = SystemdProxy::new(connection).await?;
        Ok(systemd.get_unit_file_state(TIMER).await? == "enabled")
    }

    /// The time the timer starts the update at, as its drop-in says, and
    /// when that was written.
    pub fn setting(&self) -> Setting {
        let path = self.drop_in();
        let time = std::fs::read_to_string(&path).ok().and_then(|text| {
            text.lines()
                .filter_map(|line| line.strip_prefix("OnCalendar=*-*-* "))
                .next_back()
                .and_then(|time| time.parse().ok())
        });
        let set_at = time.and_then(|_| {
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            let since = modified.duration_since(UNIX_EPOCH).ok()?;
            i64::try_from(since.as_secs()).ok()
        });
        Setting {
            time: time.unwrap_or(Time::DEFAULT),
            set_at,
        }
    }

    /// Turns the timer on at `time` through systemd at `connection`, and
    /// restarts it so the new time takes.
    pub async fn enable(&self, connection: &Connection, time: Time) -> Result<(), Error> {
        let _changing = self.changing.lock().await;
        let path = self.drop_in();
        write_drop_in(&path, time).map_err(|error| {
            Error::failed(
                "cannot keep the time",
                format!("{}: {error}", path.display()),
            )
        })?;
        let systemd = SystemdProxy::new(connection).await?;
        systemd.enable_unit_files(&[TIMER], false, false).await?;
        systemd.reload().await?;
        systemd.restart_unit(TIMER, "replace").await?;
        Ok(())
    }

    /// Turns the timer off through systemd at `connection`, keeping its
    /// time.
    pub async fn disable(&self, connection: &Connection) -> Result<(), Error> {
        let _changing = self.changing.lock().await;
        let systemd = SystemdProxy::new(connection).await?;
        systemd.disable_unit_files(&[TIMER], false).await?;
        systemd.reload().await?;
        systemd.stop_unit(TIMER, "replace").await?;
        Ok(())
    }

    fn drop_in(&self) -> PathBuf {
        self.units.join(format!("{TIMER}.d")).join("schedule.conf")
    }
}

/// Writes the drop-in at `path` whole: the empty `OnCalendar=` drops the
/// time the timer ships with, which would otherwise stay beside this one.
fn write_drop_in(path: &Path, time: Time) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = format!(
        "# Written by SaferUpdate: change it with  saferupdate schedule on HH:MM\n\
         [Timer]\nOnCalendar=\nOnCalendar=*-*-* {time}\n"
    );
    atomic::write(path, text.as_bytes(), 0o644)
}

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1",
    gen_blocking = false
)]
trait Systemd {
    fn get_unit_file_state(&self, file: &str) -> zbus::Result<String>;

    fn reload(&self) -> zbus::Result<()>;

    fn enable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
        force: bool,
    ) -> zbus::Result<(bool, Vec<(String, String, String)>)>;

    fn disable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
    ) -> zbus::Result<Vec<(String, String, String)>>;

    fn restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;

    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
}

#[cfg(test)]
mod tests {
    use super::{Setting, Time, Timer, write_drop_in};
    use jiff::ZonedDateTime;
    use std::time::Duration;

    const DAY: i64 = 86_400;
    const CATCH_UP: Duration = Duration::from_secs(3 * 86_400);

    fn at(when: &str) -> ZonedDateTime {
        format!("{when}[Europe/Berlin]").parse().unwrap()
    }

    fn at_default() -> Setting {
        Setting {
            time: Time::DEFAULT,
            set_at: None,
        }
    }

    #[test]
    fn times_are_read_as_hh_mm_only() {
        assert_eq!("03:00".parse::<Time>().unwrap(), Time::DEFAULT);
        assert_eq!("23:59".parse::<Time>().unwrap().to_string(), "23:59");
        for wrong in [
            "3:00", "24:00", "12:60", "12-00", "noon", "-1:00", "+3:00", "03:+5", "",
        ] {
            assert!(wrong.parse::<Time>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_time_is_kept_in_the_drop_in_alone() {
        let dir = tempfile::tempdir().unwrap();
        let timer = Timer::new(dir.path().to_owned());
        assert_eq!(timer.setting(), at_default());

        write_drop_in(&timer.drop_in(), "04:30".parse().unwrap()).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("saferupdate-update.timer.d/schedule.conf"))
                .unwrap(),
            "# Written by SaferUpdate: change it with  saferupdate schedule on HH:MM\n\
             [Timer]\nOnCalendar=\nOnCalendar=*-*-* 04:30\n"
        );
        let setting = timer.setting();
        assert_eq!(setting.time.to_string(), "04:30");
        assert!(setting.set_at.is_some());
        assert_eq!(
            std::fs::read_dir(dir.path().join("saferupdate-update.timer.d"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn on_time_it_runs_however_recent_the_last_update() {
        let now = at("2026-12-25T03:00:20");
        let yesterday = now.timestamp().as_second() - DAY;

        assert!(at_default().due(&now, Some(yesterday), CATCH_UP));
        assert!(at_default().due(&at("2026-12-25T04:59:00"), Some(yesterday), CATCH_UP));
    }

    #[test]
    fn a_night_missed_is_made_up_only_once_the_last_update_is_old_enough() {
        let now = at("2026-12-25T08:00:00");
        let ago = |days: i64| Some(now.timestamp().as_second() - days * DAY);

        assert!(!at_default().due(&now, ago(1), CATCH_UP));
        assert!(at_default().due(&now, ago(3), CATCH_UP));
        assert!(at_default().due(&now, None, CATCH_UP));
    }

    #[test]
    fn a_start_before_the_time_is_late_for_yesterday_s() {
        let now = at("2026-12-25T01:00:00");
        let recent = Some(now.timestamp().as_second() - DAY);
        let eleven = Setting {
            time: "23:00".parse().unwrap(),
            set_at: None,
        };

        assert!(!at_default().due(&now, recent, CATCH_UP));
        assert!(eleven.due(&at("2026-12-25T23:30:00"), recent, CATCH_UP));
    }

    #[test]
    fn a_time_set_after_it_passed_is_not_that_day_s_run() {
        let now = at("2026-12-25T10:00:05");
        let recent = Some(now.timestamp().as_second() - DAY);
        let nine = |set: &str| Setting {
            time: "09:00".parse().unwrap(),
            set_at: Some(at(set).timestamp().as_second()),
        };

        assert!(!nine("2026-12-25T10:00:00").due(&now, recent, CATCH_UP));
        assert!(nine("2026-12-25T08:59:00").due(&now, recent, CATCH_UP));
    }
}
