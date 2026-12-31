use std::env;
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::Path;

/// Sends a service-manager notification when a filesystem notify socket is available.
///
/// Abstract Linux notify sockets are deliberately ignored by this safe-only baseline;
/// the ordinary user manager exposes a filesystem socket under `$XDG_RUNTIME_DIR`.
/// Sends one datagram to systemd's inherited notification socket.
///
/// # Errors
///
/// Returns an I/O error when the configured socket cannot be bound or written.
pub fn notify(fields: &str) -> io::Result<bool> {
    let Some(socket) = env::var_os("NOTIFY_SOCKET") else {
        return Ok(false);
    };
    let path = Path::new(&socket);
    if socket.as_encoded_bytes().starts_with(b"@") {
        return Ok(false);
    }
    let sender = UnixDatagram::unbound()?;
    sender.connect(path)?;
    sender.send(fields.as_bytes())?;
    Ok(true)
}

/// Announces readiness with a human-readable status.
///
/// # Errors
///
/// Returns an I/O error from [`notify`].
pub fn ready(status: &str) -> io::Result<bool> {
    notify(&format!("READY=1\nSTATUS={status}"))
}

/// Announces orderly daemon shutdown.
///
/// # Errors
///
/// Returns an I/O error from [`notify`].
pub fn stopping() -> io::Result<bool> {
    notify("STOPPING=1\nSTATUS=Stopping")
}
