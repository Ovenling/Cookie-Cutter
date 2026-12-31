//! Explicit, cancellable transfers to the configured Pantry executable.
use std::{
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cookie_cutter_core::{
    EventNotifier, ImageMemoryBudget, ImageMemoryReservation, config::PantryConfig,
};
use cookie_cutter_render::Image;

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PNG_BYTES: usize = 11 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 8192;

enum Input {
    Text(String),
    Image {
        image: Arc<Image>,
        png: Arc<[u8]>,
        _image_memory: Option<ImageMemoryReservation>,
        _png_memory: Option<ImageMemoryReservation>,
        budget: ImageMemoryBudget,
    },
}

/// One short-lived worker. Dropping it cancels and reaps its child process.
#[derive(Debug)]
pub struct Transfer {
    result: mpsc::Receiver<Result<(), String>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Transfer {
    /// Send a decoded QR value as one literal text argument.
    ///
    /// # Errors
    /// Rejects disabled/invalid configuration or failure to create the worker.
    pub fn text(config: &PantryConfig, text: String) -> Result<Self, String> {
        Self::spawn(config, Input::Text(text), None)
    }

    /// Send finalized image pixels, retaining their budget leases until completion.
    ///
    /// # Errors
    /// Rejects disabled/invalid configuration or failure to create the worker.
    pub fn image(
        config: &PantryConfig,
        export: &crate::FinalizedExport,
        budget: ImageMemoryBudget,
        wake: EventNotifier,
    ) -> Result<Self, String> {
        Self::spawn(
            config,
            Input::Image {
                image: export.image.clone(),
                png: export.png.clone(),
                _image_memory: export.image_memory_reservation(),
                _png_memory: export.png_memory_reservation(),
                budget,
            },
            Some(wake),
        )
    }

    fn spawn(
        config: &PantryConfig,
        input: Input,
        wake: Option<EventNotifier>,
    ) -> Result<Self, String> {
        if !config.enable {
            return Err("Pantry integration is disabled".into());
        }
        config.validate().map_err(|error| error.to_string())?;
        let config = config.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (send, result) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("cookie-cutter-pantry".into())
            .spawn(move || {
                let result = transfer(&config, &input, &worker_cancel, TRANSFER_TIMEOUT);
                let _ = send.send(result);
                if let Some(wake) = wake {
                    wake.notify();
                }
            })
            .map_err(|error| format!("Could not start Pantry transfer: {error}"))?;
        Ok(Self {
            result,
            cancel,
            worker: Some(worker),
        })
    }

    pub fn poll(&mut self) -> Option<Result<(), String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("Pantry transfer stopped unexpectedly".into()))
            }
        }
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn transfer(
    config: &PantryConfig,
    input: &Input,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut command = Command::new(&config.command);
    if let Some(shelf) = &config.shelf {
        command.arg(format!("--shelf={shelf}"));
    }
    // Background imports preserve the shelf's current visibility.
    command
        .args(["add", "--background"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut _compressed_memory = None;
    let compressed;
    let payload = match input {
        Input::Text(text) => {
            command.args(["text", "--", text]).stdin(Stdio::null());
            &[][..]
        }
        Input::Image {
            image, png, budget, ..
        } => {
            if u64::from(image.width()) * u64::from(image.height()) > 32 * 1024 * 1024 {
                return Err("Pantry accepts images up to 32 megapixels".into());
            }
            command.stdin(Stdio::piped());
            if png.len() <= MAX_PNG_BYTES {
                png.as_ref()
            } else {
                // The canonical export uses stored DEFLATE. Compress large exports
                // losslessly for Pantry's CLI limit without changing Copy/Save bytes.
                let bytes = MAX_PNG_BYTES as u64 + u64::from(image.width()) * 16 + 1024 * 1024;
                _compressed_memory = Some(
                    budget
                        .try_reserve(bytes)
                        .map_err(|error| error.to_string())?,
                );
                compressed = compressed_png(image, cancel)?;
                &compressed
            }
        }
    };
    if cancel.load(Ordering::Acquire) {
        return Err("Pantry transfer cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("Pantry transfer timed out".into());
    }
    let mut child = ChildGuard(
        command
            .spawn()
            .map_err(|error| format!("Could not start {}: {error}", config.command))?,
    );
    let mut stdin = child.0.stdin.take();
    let mut stderr = child.0.stderr.take().expect("piped stderr");
    for fd in stdin
        .as_ref()
        .map(std::os::fd::AsFd::as_fd)
        .into_iter()
        .chain([std::os::fd::AsFd::as_fd(&stderr)])
    {
        let flags = rustix::fs::fcntl_getfl(fd).map_err(|error| error.to_string())?;
        rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK)
            .map_err(|error| error.to_string())?;
    }
    let mut written = 0;
    let mut errors = Vec::new();
    let mut write_error = None;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Pantry transfer cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("Pantry transfer timed out".into());
        }
        if let Some(pipe) = &mut stdin {
            match pipe.write(&payload[written..]) {
                Ok(length) => written += length,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    write_error = Some(error.to_string());
                    stdin = None;
                }
            }
            if written == payload.len() {
                stdin = None;
            }
        }
        // Observe exit before draining stderr so a final diagnostic cannot race
        // the exit status and disappear from the retryable error.
        let status = child.0.try_wait().map_err(|error| error.to_string())?;
        let mut buffer = [0; 4096];
        // Bound work even when a broken command continuously prints errors.
        for _ in 0..16 {
            match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => {
                    errors.extend_from_slice(&buffer[..length.min(MAX_ERROR_BYTES - errors.len())]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(format!("Could not read Pantry response: {error}")),
            }
        }
        if let Some(status) = status {
            if !status.success() {
                let detail = String::from_utf8_lossy(&errors);
                return Err(format!("Pantry exited with {status}: {}", detail.trim()));
            }
            if let Some(error) = write_error {
                return Err(format!("Could not send image to Pantry: {error}"));
            }
            if written != payload.len() {
                return Err("Pantry closed before receiving the complete image".into());
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn compressed_png(image: &Image, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    struct Output<'a> {
        bytes: Vec<u8>,
        cancel: &'a AtomicBool,
    }
    impl Write for Output<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::other("Pantry transfer cancelled"));
            }
            if self.bytes.len() + bytes.len() > MAX_PNG_BYTES {
                return Err(io::Error::other(
                    "Image exceeds Pantry's 11 MiB limit even after PNG compression",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output {
        bytes: Vec::with_capacity(MAX_PNG_BYTES),
        cancel,
    };
    let mut encoder = png::Encoder::new(&mut output, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    let mut stream = writer.stream_writer().map_err(|error| error.to_string())?;
    for row in image.as_rgba().chunks(image.width() as usize * 4) {
        if cancel.load(Ordering::Acquire) {
            return Err("Pantry transfer cancelled".into());
        }
        stream.write_all(row).map_err(|error| error.to_string())?;
    }
    stream.finish().map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(output.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        config: PantryConfig,
    }
    impl Fixture {
        fn new(body: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("cookie-cutter-pantry-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let command = root.join("custom pantry");
            fs::write(&command, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&command, fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                root,
                config: PantryConfig {
                    enable: true,
                    shelf: None,
                    command: command.to_str().unwrap().into(),
                },
            }
        }
        fn read(&self, suffix: &str) -> Vec<u8> {
            fs::read(self.root.join(format!("custom pantry.{suffix}"))).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }
    fn wait(transfer: &mut Transfer) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = transfer.poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "transfer did not finish");
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn image_input(image: Image) -> Input {
        let png = Arc::from(cookie_cutter_render::encode_png(&image).unwrap());
        Input::Image {
            image: Arc::new(image),
            png,
            _image_memory: None,
            _png_memory: None,
            budget: ImageMemoryBudget::new(128 * 1024 * 1024),
        }
    }
    #[test]
    fn text_and_shelf_are_literal_arguments_and_default_shelf_is_omitted() {
        let mut fixture = Fixture::new("printf '%s\\0' \"$@\" > \"$0.args\"");
        let text = "--all; $(touch should-not-exist)\nhttps://example.com/?a=1&b=2";
        let mut transfer = Transfer::text(&fixture.config, text.into()).unwrap();
        wait(&mut transfer).unwrap();
        assert_eq!(
            fixture.read("args"),
            format!("add\0--background\0text\0--\0{text}\0").as_bytes()
        );
        fixture.config.shelf = Some("--all Main Shelf".into());
        let mut transfer = Transfer::text(&fixture.config, text.into()).unwrap();
        wait(&mut transfer).unwrap();
        assert_eq!(
            fixture.read("args"),
            format!("--shelf=--all Main Shelf\0add\0--background\0text\0--\0{text}\0").as_bytes()
        );
    }
    #[test]
    fn disabled_integration_does_not_launch_a_command() {
        let mut fixture = Fixture::new("touch \"$0.started\"");
        fixture.config.enable = false;
        assert!(Transfer::text(&fixture.config, "hello".into()).is_err());
        assert!(!fixture.root.join("custom pantry.started").exists());
    }
    #[test]
    fn png_transfer_preserves_bytes_and_waits_for_success() {
        let fixture = Fixture::new("printf '%s\\0' \"$@\" > \"$0.args\"\ncat > \"$0.stdin\"");
        let input =
            image_input(Image::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128]).unwrap());
        transfer(
            &fixture.config,
            &input,
            &AtomicBool::new(false),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(fixture.read("args"), b"add\0--background\0");
        let Input::Image { png, .. } = input else {
            unreachable!()
        };
        assert_eq!(fixture.read("stdin"), png.as_ref());
    }
    #[test]
    fn large_png_transfer_compresses_losslessly_within_pantry_limit() {
        let fixture = Fixture::new("cat > \"$0.stdin\"");
        let input = image_input(
            Image::from_rgba(2048, 1536, [12, 34, 56, 128].repeat(2048 * 1536)).unwrap(),
        );
        let Input::Image {
            image, png, budget, ..
        } = &input
        else {
            unreachable!()
        };
        assert!(png.len() > MAX_PNG_BYTES);
        transfer(
            &fixture.config,
            &input,
            &AtomicBool::new(false),
            Duration::from_secs(5),
        )
        .unwrap();
        let bytes = fixture.read("stdin");
        assert!(bytes.len() <= MAX_PNG_BYTES);
        let mut reader = png::Decoder::new(io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((frame.width, frame.height), (2048, 1536));
        assert_eq!(&pixels[..frame.buffer_size()], image.as_rgba());
        assert_eq!(budget.in_use(), 0);
    }
    #[test]
    fn missing_command_and_failed_exit_are_reported() {
        let mut fixture = Fixture::new("printf 'shelf unavailable' >&2\nexit 7");
        let error =
            wait(&mut Transfer::text(&fixture.config, "hello".into()).unwrap()).unwrap_err();
        assert!(error.contains('7'), "{error}");
        assert!(error.contains("shelf unavailable"), "{error}");
        fixture.config.command.push_str("-missing");
        let error =
            wait(&mut Transfer::text(&fixture.config, "hello".into()).unwrap()).unwrap_err();
        assert!(error.contains("Could not start"), "{error}");
    }
    #[test]
    fn timeout_and_cancellation_reap_stalled_commands() {
        let fixture = Fixture::new("printf '%s' \"$$\" > \"$0.pid\"\nexec sleep 30");
        let start = Instant::now();
        let error = transfer(
            &fixture.config,
            &Input::Text("hello".into()),
            &AtomicBool::new(false),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
        let pid = String::from_utf8(fixture.read("pid")).unwrap();
        assert!(!PathBuf::from(format!("/proc/{pid}")).exists());
        let mut transfer = Transfer::text(&fixture.config, "hello".into()).unwrap();
        transfer.cancel.store(true, Ordering::Release);
        assert!(wait(&mut transfer).unwrap_err().contains("cancelled"));
    }
}
