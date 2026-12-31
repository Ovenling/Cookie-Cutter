//! System Save As through the desktop portal. D-Bus never blocks the Wayland thread.
use futures_lite::{StreamExt, future};
use std::{
    collections::HashMap,
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

type Selection = Result<Option<PathBuf>, String>;

pub struct SaveDialog {
    result: Option<mpsc::Receiver<Selection>>,
    cancel: Arc<AtomicBool>,
}

impl SaveDialog {
    pub fn new() -> Self {
        Self {
            result: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
    // Called only after every overlay has yielded stacking and keyboard focus.
    pub fn poll(&mut self) -> Option<Selection> {
        if self.result.is_none() {
            let (send, receive) = mpsc::sync_channel(1);
            let cancel = self.cancel.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("cookie-cutter-save-portal".into())
                .spawn(move || {
                    let result = async_io::block_on(choose_file(cancel));
                    let _ = send.send(result);
                })
            {
                return Some(Err(error.to_string()));
            }
            self.result = Some(receive);
        }
        match self.result.as_ref().unwrap().try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("The system file chooser stopped.".into()))
            }
        }
    }
}
impl Drop for SaveDialog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

async fn choose_file(cancel: Arc<AtomicBool>) -> Selection {
    async fn request(
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
        let connection = Connection::session().await?;
        let token = format!("cookie_cutter_{}", std::process::id());
        let sender = connection
            .unique_name()
            .ok_or("No D-Bus unique name")?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let request = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await?;
        // Subscribe before SaveFile: a fast cancel/response must not be lost.
        let mut responses = request.receive_signal("Response").await?;
        let chooser = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.FileChooser",
        )
        .await?;
        let options = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("current_name", Value::from("screenshot.png")),
            ("accept_label", Value::from("Save")),
            ("modal", Value::from(true)),
            (
                "filters",
                Value::from(vec![("PNG image", vec![(1_u32, "image/png")])]),
            ),
        ]);
        // Layer-shell has no xdg-toplevel parent handle. The overlays are lowered
        // on every output while the ordinary system dialog owns interaction.
        let handle: OwnedObjectPath = chooser
            .call("SaveFile", &("", "Save screenshot as", options))
            .await?;
        if handle.as_str() != path {
            let legacy = Proxy::new(
                &connection,
                "org.freedesktop.portal.Desktop",
                handle,
                "org.freedesktop.portal.Request",
            )
            .await?;
            let _: Result<(), _> = legacy.call("Close", &()).await;
            return Err("The file chooser returned an unsupported request handle".into());
        }
        let response = future::race(async { responses.next().await }, async {
            while !cancel.load(Ordering::Acquire) {
                async_io::Timer::after(Duration::from_millis(25)).await;
            }
            None
        })
        .await;
        let Some(response) = response else {
            let _: Result<(), _> = request.call("Close", &()).await;
            return Ok(None);
        };
        let (code, values): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
        if code == 1 {
            return Ok(None);
        }
        if code != 0 {
            return Err("The system file chooser could not choose a file".into());
        }
        let uris =
            Vec::<String>::try_from(values.get("uris").ok_or("No selected file")?.try_clone()?)?;
        if uris.len() != 1 {
            return Err("The file chooser did not return one file".into());
        }
        Ok(Some(file_path(&uris[0])?))
    }
    request(cancel).await.map_err(|e| e.to_string())
}

fn file_path(uri: &str) -> Result<PathBuf, String> {
    let path = uri
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| {
            uri.strip_prefix("file://")
                .filter(|s| s.starts_with('/'))
                .map(str::to_owned)
        })
        .ok_or("The file chooser must return a local file")?;
    if path.contains(['?', '#']) {
        return Err("Invalid file URI".into());
    }
    let mut decoded = Vec::new();
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().and_then(|b| (b as char).to_digit(16));
            let low = bytes.next().and_then(|b| (b as char).to_digit(16));
            let (Some(high), Some(low)) = (high, low) else {
                return Err("Invalid file URI escape".into());
            };
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.contains(&0) {
        return Err("Invalid file name".into());
    }
    let mut path = PathBuf::from(std::ffi::OsString::from_vec(decoded));
    if path.file_name().is_none() {
        return Err("Choose a file name".into());
    }
    if path.extension().is_none() {
        path.set_extension("png");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_paths_are_local_and_decoded_without_losing_filename_bytes() {
        assert_eq!(
            file_path("file:///tmp/a%20b%23c.png").unwrap(),
            PathBuf::from("/tmp/a b#c.png")
        );
        assert_eq!(
            file_path("file://localhost/tmp/new").unwrap(),
            PathBuf::from("/tmp/new.png")
        );
        assert_eq!(
            file_path("file:///tmp/%FF.png")
                .unwrap()
                .into_os_string()
                .into_vec(),
            b"/tmp/\xff.png"
        );
        for bad in [
            "https://example.com/x",
            "file://host/tmp/x",
            "file:///tmp/%",
            "file:///tmp/%00",
            "file:///tmp/x?y",
            "file:///",
        ] {
            assert!(file_path(bad).is_err(), "{bad}");
        }
    }
}
