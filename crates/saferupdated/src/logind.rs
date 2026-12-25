// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether anyone is signed in to the desktop, as logind knows it, to be
//! given the chance to postpone a scheduled update.

use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, proxy};

/// Whether a person is signed in: a session of a person's own, on a seat or
/// on a display, that is not closing. A locked session counts: its person
/// is still there to come back to it. The sign-in screen, the lock screen
/// and services' own sessions do not.
pub async fn anyone_signed_in(connection: &Connection) -> zbus::Result<bool> {
    let manager = ManagerProxy::new(connection).await?;
    for (_, _, _, seat, path) in manager.list_sessions().await? {
        // A session that ends while it is read is no one's.
        if let Ok(true) = session_counts(connection, path, !seat.is_empty()).await {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn session_counts(
    connection: &Connection,
    path: OwnedObjectPath,
    seated: bool,
) -> zbus::Result<bool> {
    let session = SessionProxy::builder(connection)
        .path(path)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    Ok(counts(
        &session.class().await?,
        &session.kind().await?,
        seated,
        &session.state().await?,
    ))
}

fn counts(class: &str, kind: &str, seated: bool, state: &str) -> bool {
    let a_person_s = matches!(
        class,
        "user" | "user-early" | "user-light" | "user-early-light"
    );
    let graphical = matches!(kind, "x11" | "wayland" | "mir");
    a_person_s && (seated || graphical) && state != "closing"
}

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1",
    gen_blocking = false
)]
trait Manager {
    fn list_sessions(&self) -> zbus::Result<Vec<(String, u32, String, String, OwnedObjectPath)>>;
}

#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1",
    gen_blocking = false
)]
trait Session {
    #[zbus(property)]
    fn class(&self) -> zbus::Result<String>;

    #[zbus(property, name = "Type")]
    fn kind(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
}

#[cfg(test)]
mod tests {
    use super::counts;

    #[test]
    fn a_person_on_a_seat_or_a_display_counts_locked_or_not() {
        assert!(counts("user", "wayland", true, "active"));
        assert!(counts("user", "x11", false, "online"));
        assert!(counts("user", "tty", true, "online"));
        assert!(counts("user-light", "wayland", true, "online"));
    }

    #[test]
    fn sign_in_screens_services_and_remote_shells_do_not() {
        assert!(!counts("greeter", "wayland", true, "active"));
        assert!(!counts("lock-screen", "wayland", true, "active"));
        assert!(!counts("manager", "unspecified", false, "active"));
        assert!(!counts("background", "unspecified", false, "online"));
        assert!(!counts("user", "tty", false, "active"));
        assert!(!counts("user", "wayland", true, "closing"));
    }
}
