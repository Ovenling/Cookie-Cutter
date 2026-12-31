//! Open an explicitly selected web link through the desktop portal.
use futures_lite::{StreamExt, future};
use std::{
    collections::HashMap,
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

pub struct OpenLink {
    link: Option<String>,
    result: Option<mpsc::Receiver<Result<bool, String>>>,
    cancel: Arc<AtomicBool>,
}
impl OpenLink {
    pub fn new(link: String) -> Self {
        Self {
            link: Some(link),
            result: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
    // Start after every overlay has yielded, just like the file chooser.
    pub fn poll(&mut self) -> Option<Result<bool, String>> {
        if let Some(link) = self.link.take() {
            let (send, receive) = mpsc::sync_channel(1);
            let cancel = self.cancel.clone();
            if std::thread::Builder::new()
                .name("cookie-cutter-open-link".into())
                .spawn(move || {
                    let result = async_io::block_on(open(link, cancel)).map_err(|e| e.to_string());
                    let _ = send.send(result);
                })
                .is_err()
            {
                return Some(Err("Could not start the desktop portal request".into()));
            }
            self.result = Some(receive);
        }
        match self.result.as_ref()?.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Desktop portal stopped".into())),
        }
    }
}
impl Drop for OpenLink {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

async fn open(link: String, cancel: Arc<AtomicBool>) -> Result<bool, Box<dyn std::error::Error>> {
    let connection = Connection::session().await?;
    let token = format!("cookie_cutter_qr_{}", std::process::id());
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
    let mut responses = request.receive_signal("Response").await?;
    let portal = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.OpenURI",
    )
    .await?;
    let options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let handle: OwnedObjectPath = portal.call("OpenURI", &("", link, options)).await?;
    if handle.as_str() != path {
        let legacy = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            handle,
            "org.freedesktop.portal.Request",
        )
        .await?;
        let _: Result<(), _> = legacy.call("Close", &()).await;
        return Err("Desktop portal returned an unsupported request handle".into());
    }
    let response = future::race(async { responses.next().await }, async {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !cancel.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            async_io::Timer::after(Duration::from_millis(25)).await;
        }
        None
    })
    .await;
    let Some(response) = response else {
        let _: Result<(), _> = request.call("Close", &()).await;
        return Err("Link opening was cancelled or timed out".into());
    };
    let (code, _): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
    match code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err("Desktop portal could not open the link".into()),
    }
}
