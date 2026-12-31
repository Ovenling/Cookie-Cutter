//! Literal, bounded CLI handoffs. No shell interpretation or clipboard staging.
use super::Export;
use cookie_cutter_core::config::{PantryConfig, RollingPinConfig};
use cookie_cutter_render::Image;
use std::{
    io::{self, Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REPLY: u64 = 16 * 1024;
const PANTRY_LIMIT: usize = 11 * 1024 * 1024;

fn executable(command: &str, product: &str, name: &str) -> Result<Command, String> {
    let mut path = PathBuf::from(command);
    if path
        .extension()
        .is_some_and(|extension| !extension.eq_ignore_ascii_case("exe"))
    {
        return Err(format!("Choose a Windows .exe file for {product}."));
    }
    if path.extension().is_none() {
        path.set_extension("exe");
    }
    // Ovenling's per-user installers do not modify PATH.
    if path.as_os_str().eq_ignore_ascii_case(name)
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        let installed = PathBuf::from(local)
            .join("Programs")
            .join(product)
            .join(name);
        if installed.is_absolute() && installed.is_file() {
            path = installed;
        }
    }
    let mut command = Command::new(path);
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn pantry(config: &PantryConfig) -> Result<Command, String> {
    if !config.enable {
        return Err("Pantry integration is disabled.".into());
    }
    config.validate().map_err(|e| e.to_string())?;
    let mut command = executable(&config.command, "Pantry", "pantry.exe")?;
    if let Some(shelf) = &config.shelf {
        command.arg(format!("--shelf={shelf}"));
    }
    command.args(["add", "--background"]);
    Ok(command)
}

/// A short-lived transfer. The QR tool polls without blocking the editor.
#[derive(Debug)]
pub struct Transfer {
    child: Child,
    deadline: Instant,
    product: &'static str,
}

impl Transfer {
    pub fn text(config: &PantryConfig, text: String) -> Result<Self, String> {
        Self::launch(pantry(config)?.args(["text", "--", &text]), "Pantry")
    }

    fn launch(command: &mut Command, product: &'static str) -> Result<Self, String> {
        let child = command
            .spawn()
            .map_err(|e| format!("Could not start {product}: {e}"))?;
        Ok(Self {
            child,
            deadline: Instant::now() + TIMEOUT,
            product,
        })
    }

    pub fn poll(&mut self) -> Option<Result<(), String>> {
        match self.child.try_wait() {
            Ok(Some(status)) if status.success() => Some(Ok(())),
            Ok(Some(status)) => Some(Err(format!("{} returned {status}.", self.product))),
            Ok(None) if Instant::now() < self.deadline => None,
            Ok(None) => Some(Err(format!("{} did not respond in time.", self.product))),
            Err(e) => Some(Err(format!("Cannot check {}: {e}", self.product))),
        }
    }

    fn wait(&mut self) -> Result<(), String> {
        loop {
            if let Some(result) = self.poll() {
                return result;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn image(
        command: &mut Command,
        product: &'static str,
        bytes: Vec<u8>,
        reply: bool,
    ) -> Result<Vec<u8>, String> {
        command.stdin(Stdio::piped());
        if reply {
            command.stdout(Stdio::piped());
        }
        let mut job = Self::launch(command, product)?;
        let mut stdin = job
            .child
            .stdin
            .take()
            .ok_or("Cannot send the screenshot.")?;
        let stdout = job.child.stdout.take();
        // An unresponsive recipient must not stall a write on the GUI thread.
        // Bound both the reply size and total duration, including inherited pipes.
        let (send, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("screenshot-handoff".into())
            .spawn(move || {
                let result: io::Result<Vec<u8>> = (|| {
                    stdin.write_all(&bytes)?;
                    drop(stdin);
                    let mut output = Vec::new();
                    if let Some(pipe) = stdout {
                        pipe.take(MAX_REPLY + 1).read_to_end(&mut output)?;
                        if output.len() as u64 > MAX_REPLY {
                            return Err(io::Error::other("Oversized application reply."));
                        }
                    }
                    Ok(output)
                })();
                let _ = send.send(result);
            })
            .map_err(|e| format!("Cannot start image transfer: {e}"))?;
        let output = receive
            .recv_timeout(job.deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("{product} did not receive the screenshot in time."))?
            .map_err(|e| format!("Could not send the screenshot to {product}: {e}"))?;
        job.wait()?;
        Ok(output)
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub(super) fn pin(config: &RollingPinConfig, exports: Vec<Export>) -> Result<(), String> {
    if !config.enable {
        return Err("Rolling Pin integration is disabled.".into());
    }
    config.validate().map_err(|e| e.to_string())?;
    let command = || executable(&config.command, "Rolling Pin", "rolling-pin.exe");
    let mut presented: Vec<Uuid> = Vec::new();
    for export in exports {
        let mut cli = command()?;
        cli.arg("--json")
            .arg("--x")
            .arg(export.left.to_string())
            .arg("--y")
            .arg(export.top.to_string());
        let result = Transfer::image(&mut cli, "Rolling Pin", export.png, true).and_then(|reply| {
            #[derive(serde::Deserialize)]
            struct Reply {
                pin_id: Uuid,
            }
            serde_json::from_slice::<Reply>(&reply)
                .map(|r| r.pin_id)
                .map_err(|_| "Rolling Pin did not confirm a displayed image.".to_owned())
        });
        match result {
            Ok(id) => presented.push(id),
            Err(error) => {
                // Only roll back the IDs confirmed for this batch.
                for id in presented {
                    if let Ok(mut close) = command()
                        && let Ok(mut job) =
                            Transfer::launch(close.arg("close").arg(id.to_string()), "Rolling Pin")
                    {
                        let _ = job.wait();
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

pub(super) fn send(config: &PantryConfig, exports: Vec<Export>) -> Result<(), String> {
    let mut command = pantry(config)?;
    for (index, export) in exports.into_iter().enumerate() {
        Transfer::image(&mut command, "Pantry", export.png, false)
            .map_err(|e| format!("Sent {index} images. {e}"))?;
    }
    Ok(())
}

/// Preserve exact PNG bytes when possible. Pantry's input limit may require
/// lossless compression of the renderer's stored-DEFLATE PNG.
pub(super) fn prepare(image: &Image, original: Vec<u8>) -> Result<Vec<u8>, String> {
    if u64::from(image.width()) * u64::from(image.height()) > 32 * 1024 * 1024 {
        return Err("Pantry accepts images up to 32 megapixels.".into());
    }
    if original.len() <= PANTRY_LIMIT {
        return Ok(original);
    }
    drop(original);
    let mut compressed = vec![0; PANTRY_LIMIT];
    let mut space = compressed.as_mut_slice();
    let mut encoder = png::Encoder::new(&mut space, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let mut stream = writer.stream_writer().map_err(|e| e.to_string())?;
    for row in image.as_rgba().chunks_exact(image.width() as usize * 4) {
        stream
            .write_all(row)
            .map_err(|_| "The screenshot exceeds Pantry's 11 MiB limit.")?;
    }
    stream
        .finish()
        .map_err(|_| "The screenshot exceeds Pantry's 11 MiB limit.")?;
    writer
        .finish()
        .map_err(|_| "The screenshot exceeds Pantry's 11 MiB limit.")?;
    let used = PANTRY_LIMIT - space.len();
    compressed.truncate(used);
    compressed.shrink_to_fit();
    Ok(compressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_name_is_literal_and_disabled_integration_does_not_launch() {
        let mut config = PantryConfig::default();
        assert!(pantry(&config).is_err());
        config.enable = true;
        config.shelf = Some("--all My Shelf".into());
        let cli = pantry(&config).unwrap();
        assert_eq!(
            cli.get_args().collect::<Vec<_>>(),
            ["--shelf=--all My Shelf", "add", "--background"]
        );
        config.command = "broken.cmd".into();
        assert!(pantry(&config).is_err());
    }

    #[test]
    fn pantry_keeps_the_exact_encoded_png_when_it_fits() {
        let image = Image::from_rgba(1, 1, vec![14, 28, 42, 80]).unwrap();
        let png = cookie_cutter_render::encode_png(&image).unwrap();
        assert_eq!(prepare(&image, png.clone()).unwrap(), png);
    }
}
