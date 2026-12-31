//! Bounded handoffs to the independent Rolling Pin application.
use cookie_cutter_core::{EventNotifier, GlobalLogical, Point, config::RollingPinConfig};
use cookie_cutter_ipc::RuntimePaths;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use uuid::Uuid;

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;

/// A connection-scoped capture exclusion. Dropping it releases the hold,
/// including on capture failure, cancellation, panic or process termination.
#[derive(Debug)]
pub struct CaptureHold {
    _stream: UnixStream,
}

impl CaptureHold {
    /// Exclude Rolling Pin's images without starting an absent daemon.
    ///
    /// # Errors
    /// Returns a diagnostic when a running daemon cannot confirm exclusion.
    pub fn acquire(
        config: &cookie_cutter_core::Config,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Option<Self>, String> {
        if !config.rolling_pin.enable || config.capture.include_rolling_pin {
            return Ok(None);
        }
        let paths = RuntimePaths::discover().map_err(|error| error.to_string())?;
        paths
            .validate_runtime_root()
            .map_err(|error| error.to_string())?;
        let directory = paths.runtime_root().join("ing.ovenl.rolling_pin");
        let uid = rustix::process::geteuid().as_raw();
        match fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.uid() == uid
                    && metadata.mode() & 0o777 == 0o700 => {}
            Ok(_) => {
                return Err("Rolling Pin's runtime directory is not private and user-owned".into());
            }
            Err(error) => return Err(format!("Could not inspect Rolling Pin: {error}")),
        }
        let socket = directory.join("control.sock");
        match fs::symlink_metadata(&socket) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(metadata)
                if metadata.file_type().is_socket()
                    && metadata.uid() == uid
                    && metadata.mode() & 0o777 == 0o600 => {}
            Ok(_) => {
                return Err("Rolling Pin's control socket is not private and user-owned".into());
            }
            Err(error) => return Err(format!("Could not inspect Rolling Pin: {error}")),
        }
        Self::at_socket(&socket, cancel, timeout)
    }

    fn at_socket(
        path: &Path,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Option<Self>, String> {
        let mut stream = match UnixStream::connect(path) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("Could not contact Rolling Pin: {error}")),
        };
        stream
            .set_read_timeout(Some(Duration::from_millis(20)))
            .map_err(message)?;
        stream
            .set_write_timeout(Some(Duration::from_millis(100)))
            .map_err(message)?;
        stream
            .write_all(b"{\"command\":\"capture-hold\"}\n")
            .map_err(message)?;
        let deadline = Instant::now() + timeout;
        let mut bytes = Vec::new();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Rolling Pin capture hold cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err("Rolling Pin did not hide its pins before the capture deadline".into());
            }
            let mut byte = [0];
            match stream.read(&mut byte) {
                Ok(0) => return Err("Rolling Pin disconnected before hiding its pins".into()),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => bytes.push(byte[0]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    return Err(format!(
                        "Could not read Rolling Pin's capture acknowledgement: {error}"
                    ));
                }
            }
            if bytes.len() > MAX_RESPONSE_BYTES {
                return Err("Rolling Pin's capture response is too large".into());
            }
        }
        let response: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid Rolling Pin capture response: {error}"))?;
        if response["ok"] != true || response["result"]["hidden"] != true {
            let detail = response["error"]
                .as_str()
                .unwrap_or("capture hold was not confirmed");
            return Err(format!("Rolling Pin could not exclude its pins: {detail}"));
        }
        Ok(Some(Self { _stream: stream }))
    }
}

/// One image handoff. Its PNG lease stays alive until the subprocess finishes.
/// The owner explicitly accepts a completed pin; dropping an unaccepted result
/// compensates it with Rolling Pin's Close command.
#[derive(Debug)]
pub struct Transfer {
    result: mpsc::Receiver<Result<Uuid, String>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    config: RollingPinConfig,
    completed: Option<Uuid>,
    accepted: bool,
}

impl Transfer {
    /// Transfer the exact finalized PNG, waiting for Rolling Pin's first frame.
    ///
    /// # Errors
    /// Rejects disabled/invalid configuration and unavailable worker resources.
    pub fn image(
        config: &RollingPinConfig,
        export: &crate::FinalizedExport,
        output: Option<String>,
        position: Option<Point<GlobalLogical>>,
        wake: EventNotifier,
    ) -> Result<Self, String> {
        if !config.enable {
            return Err("Rolling Pin integration is disabled".into());
        }
        config.validate().map_err(message)?;
        let png = export.png.clone();
        let memory = export.png_memory_reservation();
        let worker_config = config.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (send, result) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("cookie-cutter-rolling-pin".into())
            .spawn(move || {
                let _memory = memory;
                let result = (|| {
                    let paths = RuntimePaths::discover().map_err(message)?;
                    paths.ensure_socket_dir().map_err(message)?;
                    let staged = StagedPng::create(paths.socket_dir(), &png, &worker_cancel)?;
                    send_image(
                        &worker_config,
                        &staged.path,
                        output.as_deref(),
                        position,
                        &worker_cancel,
                        TRANSFER_TIMEOUT,
                    )
                })();
                let _ = send.send(result);
                wake.notify();
            })
            .map_err(|error| format!("Could not start Rolling Pin handoff: {error}"))?;
        Ok(Self {
            result,
            cancel,
            worker: Some(worker),
            config: config.clone(),
            completed: None,
            accepted: false,
        })
    }

    pub fn poll(&mut self) -> Option<Result<Uuid, String>> {
        match self.result.try_recv() {
            Ok(result) => {
                if let Ok(id) = &result {
                    self.completed = Some(*id);
                }
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("Rolling Pin handoff stopped unexpectedly".into()))
            }
        }
    }

    /// Retain a successful, owner-acknowledged external pin.
    pub fn accept(&mut self) {
        self.accepted = true;
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if !self.accepted {
            let id = self
                .completed
                .or_else(|| self.result.try_recv().ok().and_then(Result::ok));
            if let Some(id) = id {
                close_pin(&self.config, id);
            }
        }
    }
}

/// Cookie Cutter owns the staged PNG so cancelling the external CLI cannot
/// strand a screenshot in Rolling Pin's stdin-import directory.
struct StagedPng {
    path: std::path::PathBuf,
}
impl StagedPng {
    fn create(directory: &Path, png: &[u8], cancel: &AtomicBool) -> Result<Self, String> {
        let path = directory.join(format!("rolling-pin-{}.png", Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(message)?;
        let staged = Self { path };
        for bytes in png.chunks(64 * 1024) {
            if cancel.load(Ordering::Acquire) {
                return Err("Rolling Pin handoff cancelled".into());
            }
            file.write_all(bytes).map_err(message)?;
        }
        file.flush().map_err(message)?;
        Ok(staged)
    }
}
impl Drop for StagedPng {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn nonblocking(fd: &impl std::os::fd::AsFd) -> Result<(), String> {
    let flags = rustix::fs::fcntl_getfl(fd).map_err(message)?;
    rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK).map_err(message)
}

fn drain(reader: &mut impl Read, bytes: &mut Vec<u8>) -> Result<(), String> {
    let mut buffer = [0; 4096];
    for _ in 0..16 {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => {
                if bytes.len() + length > MAX_RESPONSE_BYTES {
                    return Err("Rolling Pin's response is too large".into());
                }
                bytes.extend_from_slice(&buffer[..length]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(format!("Could not read Rolling Pin's response: {error}")),
        }
    }
    Ok(())
}

fn pin_id(bytes: &[u8]) -> Result<Uuid, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid Rolling Pin response: {error}"))?;
    value["pin_id"]
        .as_str()
        .ok_or_else(|| "Rolling Pin did not return a presented pin ID".to_owned())?
        .parse()
        .map_err(|_| "Rolling Pin returned an invalid pin ID".into())
}

fn send_image(
    config: &RollingPinConfig,
    path: &Path,
    output: Option<&str>,
    position: Option<Point<GlobalLogical>>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Uuid, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Rolling Pin handoff cancelled".into());
    }
    let mut command = Command::new(&config.command);
    command
        .arg(path)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(output) = output {
        command.args(["--output", output]);
    }
    if let Some(position) = position {
        command.arg("--x").arg(position.x.to_string());
        command.arg("--y").arg(position.y.to_string());
    }
    let mut child =
        ChildGuard(command.spawn().map_err(|error| {
            format!("Could not start Rolling Pin ({}): {error}", config.command)
        })?);
    let mut stdout = child.0.stdout.take().expect("piped stdout");
    let mut stderr = child.0.stderr.take().expect("piped stderr");
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    let deadline = Instant::now() + timeout;
    let mut response = Vec::new();
    let mut errors = Vec::new();
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = child.0.kill();
            let _ = child.0.wait();
            drain(&mut stdout, &mut response)?;
            // A response may have crossed the pipe just before cancellation.
            // Return the ID to Drop so that already-presented pin is removed.
            if let Ok(id) = pin_id(&response) {
                close_pin(config, id);
            }
            return Err("Rolling Pin handoff cancelled or timed out".into());
        }
        let status = child.0.try_wait().map_err(message)?;
        drain(&mut stdout, &mut response)?;
        drain(&mut stderr, &mut errors)?;
        if let Some(status) = status {
            if !status.success() {
                return Err(format!(
                    "Rolling Pin exited with {status}: {}",
                    String::from_utf8_lossy(&errors).trim()
                ));
            }
            return pin_id(&response);
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn close_pin(config: &RollingPinConfig, id: Uuid) {
    let Ok(child) = Command::new(&config.command)
        .args(["close", &id.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let mut child = ChildGuard(child);
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if child.0.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
        thread,
    };

    #[test]
    fn capture_hold_waits_for_hide_ack_and_releases_on_drop() {
        let path = std::env::temp_dir().join(format!("cc-hold-{}", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request).unwrap(),
                serde_json::json!({"command":"capture-hold"})
            );
            stream
                .write_all(b"{\"ok\":true,\"result\":{\"hidden\":true},\"error\":null}\n")
                .unwrap();
            let mut byte = [0];
            assert_eq!(stream.read(&mut byte).unwrap(), 0);
        });
        let hold =
            CaptureHold::at_socket(&path, &AtomicBool::new(false), Duration::from_secs(1)).unwrap();
        assert!(
            hold.is_some(),
            "a running daemon requires a confirmed capture hold"
        );
        drop(hold);
        server.join().unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_daemon_needs_no_capture_hold() {
        let path = std::env::temp_dir().join(format!("cc-absent-{}", Uuid::new_v4()));
        assert!(
            CaptureHold::at_socket(&path, &AtomicBool::new(false), Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn running_daemon_must_confirm_hidden_pins() {
        let path = std::env::temp_dir().join(format!("cc-reject-{}", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            stream
                .write_all(b"{\"ok\":false,\"result\":null,\"error\":\"unsupported request\"}\n")
                .unwrap();
        });
        assert!(
            CaptureHold::at_socket(&path, &AtomicBool::new(false), Duration::from_secs(1)).is_err()
        );
        server.join().unwrap();
        fs::remove_file(path).unwrap();
    }
    struct CommandFixture {
        directory: std::path::PathBuf,
        config: RollingPinConfig,
    }
    impl CommandFixture {
        fn new(body: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let directory = std::env::temp_dir().join(format!("cc bridge {}", Uuid::new_v4()));
            fs::create_dir(&directory).unwrap();
            let path = directory.join("rolling pin");
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                directory,
                config: RollingPinConfig {
                    enable: true,
                    command: path.to_string_lossy().into_owned(),
                },
            }
        }
        fn path(&self, suffix: &str) -> std::path::PathBuf {
            self.directory.join(format!("rolling pin{suffix}"))
        }
    }
    impl Drop for CommandFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn image_handoff_preserves_png_and_literal_output_and_position_arguments() {
        for position in [Some(Point::new(-1280.25, -300.5)), None] {
            let fixture = CommandFixture::new(
                r#"printf '%s\n' "$@" > "$0.args"
cat "$1" > "$0.png"
printf '{"pin_id":"0255f27d-209a-4617-bc2d-f138be5958e4"}\n'"#,
            );
            let png = b"\x89PNG\r\n\0\xff";
            let staged =
                StagedPng::create(&fixture.directory, png, &AtomicBool::new(false)).unwrap();
            let id = send_image(
                &fixture.config,
                &staged.path,
                Some("Display name; literal"),
                position,
                &AtomicBool::new(false),
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(id.to_string(), "0255f27d-209a-4617-bc2d-f138be5958e4");
            assert_eq!(fs::read(fixture.path(".png")).unwrap(), png);
            let expected = if position.is_some() {
                "--json\n--output\nDisplay name; literal\n--x\n-1280.25\n--y\n-300.5\n"
            } else {
                "--json\n--output\nDisplay name; literal\n"
            };
            assert_eq!(
                fs::read_to_string(fixture.path(".args")).unwrap(),
                format!("{}\n{expected}", staged.path.display())
            );
        }
    }

    #[test]
    fn handoff_timeout_cannot_publish_a_pin_success() {
        let fixture = CommandFixture::new(
            r#"if [ "$1" = close ]; then exit 0; fi
cat "$1" >/dev/null
printf '{"pin_id":"0255f27d-209a-4617-bc2d-f138be5958e4"}\n'
exec sleep 20"#,
        );
        let staged =
            StagedPng::create(&fixture.directory, b"png", &AtomicBool::new(false)).unwrap();
        assert!(
            send_image(
                &fixture.config,
                &staged.path,
                None,
                None,
                &AtomicBool::new(false),
                Duration::from_millis(40)
            )
            .is_err()
        );
    }

    #[test]
    fn invalid_or_failed_handoff_is_never_successful() {
        for body in [
            r#"cat "$1" >/dev/null; printf '{}'"#,
            r#"cat "$1" >/dev/null; printf 'not a pin' >&2; exit 1"#,
        ] {
            let fixture = CommandFixture::new(body);
            let staged =
                StagedPng::create(&fixture.directory, b"png", &AtomicBool::new(false)).unwrap();
            assert!(
                send_image(
                    &fixture.config,
                    &staged.path,
                    None,
                    None,
                    &AtomicBool::new(false),
                    Duration::from_secs(1)
                )
                .is_err()
            );
        }
    }
    #[test]
    fn staged_png_is_private_and_removed_after_error_or_success() {
        let fixture = CommandFixture::new("exit 0");
        let staged =
            StagedPng::create(&fixture.directory, b"exact png", &AtomicBool::new(false)).unwrap();
        let path = staged.path.clone();
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(fs::read(&path).unwrap(), b"exact png");
        drop(staged);
        assert!(!path.exists());
        assert!(
            StagedPng::create(&fixture.directory, b"cancelled", &AtomicBool::new(true)).is_err()
        );
        assert_eq!(
            fs::read_dir(&fixture.directory).unwrap().count(),
            1,
            "only the executable remains after cancellation"
        );
    }
}
