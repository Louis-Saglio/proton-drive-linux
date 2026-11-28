//! The two things the daemon tells systemd (`Type=notify`): `READY=1` once it is up, `STOPPING=1`
//! when it starts to stop. One datagram to `$NOTIFY_SOCKET` each, by the standard library: the
//! protocol is that line and nothing more (ARCHITECTURE § 2, `sd-notify` refused).

use std::ffi::OsStr;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    #[error("$NOTIFY_SOCKET is not a socket address: {0}")]
    Address(#[source] std::io::Error),
    #[error("cannot tell systemd: {0}")]
    Send(#[source] std::io::Error),
}

/// Sends `state` (`READY=1`, `STOPPING=1`) to systemd's `socket` (a path, or `@name` in the
/// abstract namespace). Outside systemd there is no socket, and nothing to do.
pub fn notify(socket: Option<&OsStr>, state: &str) -> Result<(), NotifyError> {
    let Some(socket) = socket.filter(|socket| !socket.is_empty()) else {
        return Ok(());
    };
    let address = match socket.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name),
        None => SocketAddr::from_pathname(socket),
    }
    .map_err(NotifyError::Address)?;
    let sender = UnixDatagram::unbound().map_err(NotifyError::Send)?;
    sender
        .send_to_addr(state.as_bytes(), &address)
        .map(|_| ())
        .map_err(NotifyError::Send)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_reach_the_socket_and_nothing_is_sent_without_one() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notify");
        let receiver = UnixDatagram::bind(&path).unwrap();
        notify(Some(path.as_os_str()), "READY=1").unwrap();
        let mut buffer = [0_u8; 64];
        let read = receiver.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..read], b"READY=1");
        notify(None, "READY=1").unwrap();
        notify(Some(OsStr::new("")), "READY=1").unwrap();
        assert!(notify(Some(folder.path().join("absent").as_os_str()), "READY=1").is_err());
    }
}
