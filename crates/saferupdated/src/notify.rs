// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Telling systemd how the service is doing, by `sd_notify`'s protocol: a
//! datagram to the socket systemd names in `NOTIFY_SOCKET`.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

/// The service has its name and serves calls.
pub fn ready() {
    send("READY=1");
}

/// The service is going: systemd queues new calls for the next instance
/// rather than handing them to this one.
pub fn stopping() {
    send("STOPPING=1");
}

/// Sends `state`, when systemd started the service. A service started any
/// other way has no one to tell, and a failure costs only the message.
fn send(state: &str) {
    if let Some(socket) = env::var_os("NOTIFY_SOCKET")
        && let Err(error) = send_to(&socket, state)
    {
        eprintln!("cannot tell systemd how the service is: {error}");
    }
}

/// Sends `state` to `socket`, a path or, after `@`, an abstract name.
fn send_to(socket: &OsStr, state: &str) -> io::Result<()> {
    let address = match socket.as_bytes() {
        [b'@', name @ ..] => SocketAddr::from_abstract_name(name)?,
        _ => SocketAddr::from_pathname(socket)?,
    };
    UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), &address)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::send_to;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn the_state_reaches_the_socket_systemd_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let socket = UnixDatagram::bind(&path).unwrap();

        send_to(path.as_os_str(), "READY=1").unwrap();

        let mut buffer = [0; 64];
        let length = socket.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], b"READY=1");
    }
}
