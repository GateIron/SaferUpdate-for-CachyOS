// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The errors the service replies with: its own, and the standard ones for
//! authorization and arguments.
//!
//! zbus's `DBusError` derive is not used: it puts one prefix before every
//! name, so the standard names cannot sit beside the service's own, and it
//! replies to any `zbus::Error` as `org.freedesktop.zbus.Error`.

use std::fmt;
use zbus::DBusError;
use zbus::message::{Header, Message};
use zbus::names::ErrorName;

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// polkit refused the caller.
    AccessDenied(String),
    /// polkit would ask for a password, and the call does not allow it.
    InteractiveAuthorizationRequired(String),
    /// An argument is not one the method takes.
    InvalidArgs(String),
    /// Another operation is running.
    Busy,
    /// Nothing is running that the call could stop or postpone.
    Idle,
    /// A check refused the update before anything changed.
    Refused(String),
    /// The operation was asked to stop, and stopped, or the person closed
    /// the password prompt.
    Cancelled,
    /// The operation failed.
    Failed(String),
}

impl Error {
    /// A failure, told to the caller, who may be anyone, as what failed,
    /// and to the journal with why, which can name the machine's files.
    pub fn failed(what: &str, why: impl fmt::Display) -> Self {
        eprintln!("{what}: {why}");
        Self::Failed(what.to_owned())
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::AccessDenied(_) => "org.freedesktop.DBus.Error.AccessDenied",
            Self::InteractiveAuthorizationRequired(_) => {
                "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired"
            }
            Self::InvalidArgs(_) => "org.freedesktop.DBus.Error.InvalidArgs",
            Self::Busy => "com.gateiron.SaferUpdate1.Error.Busy",
            Self::Idle => "com.gateiron.SaferUpdate1.Error.Idle",
            Self::Refused(_) => "com.gateiron.SaferUpdate1.Error.Refused",
            Self::Cancelled => "com.gateiron.SaferUpdate1.Error.Cancelled",
            Self::Failed(_) => "com.gateiron.SaferUpdate1.Error.Failed",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied(why)
            | Self::InteractiveAuthorizationRequired(why)
            | Self::InvalidArgs(why)
            | Self::Refused(why)
            | Self::Failed(why) => f.write_str(why),
            Self::Busy => f.write_str("another operation is running"),
            Self::Idle => f.write_str("nothing is running that this could stop"),
            Self::Cancelled => f.write_str("it was stopped"),
        }
    }
}

impl std::error::Error for Error {}

impl DBusError for Error {
    fn create_reply(&self, call: &Header<'_>) -> zbus::Result<Message> {
        Message::error(call, self.name())?.build(&(self.to_string(),))
    }

    fn name(&self) -> ErrorName<'_> {
        ErrorName::from_static_str_unchecked(self.kind())
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::AccessDenied(why)
            | Self::InteractiveAuthorizationRequired(why)
            | Self::InvalidArgs(why)
            | Self::Refused(why)
            | Self::Failed(why) => Some(why),
            Self::Busy | Self::Idle | Self::Cancelled => None,
        }
    }
}

/// A call the service made on the bus failed: the message keeps the
/// error's name and description.
impl From<zbus::Error> for Error {
    fn from(error: zbus::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<saferupdate_core::Error> for Error {
    fn from(error: saferupdate_core::Error) -> Self {
        match error {
            saferupdate_core::Error::Cancelled => Self::Cancelled,
            saferupdate_core::Error::Refused(refusal) => Self::Refused(refusal.to_string()),
            error => {
                eprintln!("{}", chain(&error));
                Self::Failed(error.to_string())
            }
        }
    }
}

/// An error and each of its causes, as one line.
pub fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line = format!("{line}: {cause}");
        source = cause.source();
    }
    line
}
