//! Borrow a capture hold from an existing Rolling Pin instance. The connection
//! itself is the lease, so an error, cancelled capture or exit releases it.
use cookie_cutter_core::Config;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use uds_windows::UnixStream;

pub fn capture_hold(config: &Config) -> Result<Option<UnixStream>, String> {
    if !config.rolling_pin.enable || config.capture.include_rolling_pin {
        return Ok(None);
    }
    let Some(root) = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return Err("Missing local application data folder.".into());
    };
    let session = ovenling_windows::session_id().map_err(|e| e.to_string())?;
    let path = root
        .join("ing.ovenl.rolling_pin")
        .join(format!("pins-{session}.sock"));
    // Winsock can report a network error for a missing AF_UNIX endpoint.
    // Skip it without starting a worker or launching Rolling Pin.
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot check Rolling Pin: {e}")),
    }
    let timeout = Duration::from_millis(u64::from(config.capture.capture_timeout_ms));
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::sync_channel(1);
    // Socket timeouts cover I/O but not connect. Include that step in the
    // caller's deadline, and don't request a hold after missing the deadline.
    thread::Builder::new()
        .name("pin-exclusion".into())
        .spawn(move || {
            let _ = tx.send(request(path, deadline));
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "Timed out waiting for Rolling Pin to hide its images.".to_string())?
        .map_err(|e| format!("Could not hide Rolling Pin images: {e}"))
}

fn request(path: PathBuf, deadline: Instant) -> io::Result<Option<UnixStream>> {
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::AddrNotAvailable
                    | io::ErrorKind::NetworkDown
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    stream.set_write_timeout(Some(remaining()?))?;
    stream.write_all(b"{\"command\":\"capture-hold\"}\n")?;
    let mut reply = [0u8; 4096];
    let mut used = 0;
    while used < reply.len() {
        stream.set_read_timeout(Some(remaining()?))?;
        let count = stream.read(&mut reply[used..])?;
        if count == 0 {
            break;
        }
        used += count;
        if reply[used - 1] == b'\n' {
            let ack: serde_json::Value = serde_json::from_slice(&reply[..used])?;
            if ack["ok"] == true && ack["result"]["hidden"] == true {
                return Ok(Some(stream));
            }
            break;
        }
    }
    Err(io::Error::other(
        "Rolling Pin did not confirm that its images are hidden.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_hold_when_disabled_or_included() {
        let mut config = Config::default();
        config.rolling_pin.enable = true;
        config.capture.include_rolling_pin = true;
        assert!(capture_hold(&config).unwrap().is_none());
        config.capture.include_rolling_pin = false;
        config.rolling_pin.enable = false;
        assert!(capture_hold(&config).unwrap().is_none());
    }
}
