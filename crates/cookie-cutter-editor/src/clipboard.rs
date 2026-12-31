//! Focused text clipboard transfers; no blocking IO in the presentation loop.
use super::*;
use smithay_client_toolkit::data_device_manager::{
    DataDeviceManagerState, ReadPipe, WritePipe,
    data_device::{DataDevice, DataDeviceHandler},
    data_offer::{DataOfferHandler, DragOffer},
    data_source::{CopyPasteSource, DataSourceHandler},
};
use std::{
    io,
    os::fd::AsFd,
    sync::{Arc, mpsc},
    time::Duration,
};
use wayland_client::{
    globals::GlobalList,
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource,
    },
};
const LIMIT: usize = 1024 * 1024;
const MIMES: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];
struct Paste {
    pipe: ReadPipe,
    bytes: Vec<u8>,
    canvas: usize,
    deadline: Instant,
}
struct Copy {
    pipe: WritePipe,
    bytes: Arc<Vec<u8>>,
    written: usize,
    deadline: Instant,
}
#[derive(Default)]
pub struct Clipboard {
    x11: bool,
    receive: Option<mpsc::Receiver<(usize, String)>>,
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    source: Option<CopyPasteSource>,
    bytes: Arc<Vec<u8>>,
    paste: Option<Paste>,
    copies: Vec<Copy>,
    png: bool,
    pub serial: u32,
}
impl Clipboard {
    pub fn x11() -> Self {
        Self {
            x11: true,
            ..Self::default()
        }
    }
    pub fn store_x11(&self, text: &str) {
        if text.len() <= LIMIT {
            let _ = ovenling_x11::selection::publish_text(text);
        }
    }
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Self {
        Self {
            manager: DataDeviceManagerState::bind(globals, qh).ok(),
            ..Self::default()
        }
    }
    pub fn seat(&mut self, qh: &QueueHandle<App>, seat: &wl_seat::WlSeat) {
        if self.device.is_none()
            && let Some(manager) = &self.manager
        {
            self.device = Some(manager.get_data_device(qh, seat));
        }
    }
    pub fn store(&mut self, qh: &QueueHandle<App>, text: String) {
        if text.len() > LIMIT || self.serial == 0 {
            return;
        }
        if let (Some(manager), Some(device)) = (&self.manager, &self.device) {
            let source = manager.create_copy_paste_source(qh, MIMES.map(str::to_owned));
            source.set_selection(device, self.serial);
            self.source = Some(source);
            self.bytes = Arc::new(text.into_bytes());
            self.png = false;
        }
    }
    #[allow(
        dead_code,
        reason = "shared by the settings helper, which only copies text"
    )]
    pub fn store_png(&mut self, qh: &QueueHandle<App>, bytes: Vec<u8>) -> bool {
        if self.serial == 0 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return false;
        }
        let (Some(manager), Some(device)) = (&self.manager, &self.device) else {
            return false;
        };
        let source = manager.create_copy_paste_source(qh, ["image/png".to_owned()]);
        source.set_selection(device, self.serial);
        self.source = Some(source);
        self.bytes = Arc::new(bytes);
        self.png = true;
        self.paste = None;
        self.copies.clear();
        true
    }
    pub fn load(&mut self, canvas: usize) {
        if self.x11 {
            if self.receive.is_none() {
                let (send, receive) = mpsc::sync_channel(1);
                self.receive = Some(receive);
                let _ = std::thread::Builder::new()
                    .name("x11-paste".into())
                    .spawn(move || {
                        if let Ok(reader) = ovenling_x11::selection::Reader::clipboard()
                            && let Ok(types) = reader.formats()
                            && let Some(mime) =
                                MIMES.iter().find(|m| types.iter().any(|t| t == **m))
                            && let Ok(bytes) = reader.read(mime, LIMIT, Duration::from_secs(2))
                            && let Ok(text) = String::from_utf8(bytes)
                        {
                            let _ = send.send((canvas, text));
                        }
                    });
            }
            return;
        }
        let Some(offer) = self
            .device
            .as_ref()
            .and_then(|d| d.data().selection_offer())
        else {
            return;
        };
        let mime = offer.with_mime_types(|types| {
            MIMES
                .iter()
                .find(|m| types.iter().any(|t| t == **m))
                .map(|m| (*m).to_owned())
        });
        if let Some(mime) = mime
            && let Ok(pipe) = offer.receive(mime)
            && nonblocking(&pipe).is_ok()
        {
            self.paste = Some(Paste {
                pipe,
                bytes: Vec::new(),
                canvas,
                deadline: Instant::now() + Duration::from_secs(2),
            });
        }
    }
    pub fn pending(&self) -> bool {
        self.receive.is_some() || self.paste.is_some() || !self.copies.is_empty()
    }
    pub fn pump(&mut self) -> Option<(usize, String)> {
        if let Some(rx) = &self.receive {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                value => {
                    self.receive = None;
                    return value.ok();
                }
            }
        }
        let now = Instant::now();
        self.copies.retain_mut(|copy| {
            if now >= copy.deadline {
                return false;
            }
            while copy.written < copy.bytes.len() {
                match copy.pipe.write(&copy.bytes[copy.written..]) {
                    Ok(0) => return false,
                    Ok(n) => copy.written += n,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return false,
                }
            }
            false
        });
        let mut finished = false;
        let mut result = None;
        if let Some(paste) = &mut self.paste {
            if now >= paste.deadline {
                finished = true;
            } else {
                loop {
                    let mut bytes = [0_u8; 8192];
                    match paste.pipe.read(&mut bytes) {
                        Ok(0) => {
                            result = String::from_utf8(std::mem::take(&mut paste.bytes))
                                .ok()
                                .map(|text| (paste.canvas, text));
                            finished = true;
                            break;
                        }
                        Ok(n) if paste.bytes.len() + n <= LIMIT => {
                            paste.bytes.extend_from_slice(&bytes[..n])
                        }
                        Ok(_) => {
                            finished = true;
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            finished = true;
                            break;
                        }
                    }
                }
            }
        }
        if finished {
            self.paste = None;
        }
        result
    }
}
fn nonblocking(fd: &impl AsFd) -> io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(fd)?;
    rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK)?;
    Ok(())
}
impl DataDeviceHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        _: f64,
        _: f64,
        _: &wl_surface::WlSurface,
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}
impl DataOfferHandler for App {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}
impl DataSourceHandler for App {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        pipe: WritePipe,
    ) {
        if self
            .clipboard
            .source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
            && ((self.clipboard.png && mime == "image/png")
                || (!self.clipboard.png && MIMES.contains(&mime.as_str())))
            && self.clipboard.copies.len() < 4
            && nonblocking(&pipe).is_ok()
        {
            self.clipboard.copies.push(Copy {
                pipe,
                bytes: self.clipboard.bytes.clone(),
                written: 0,
                deadline: Instant::now() + Duration::from_secs(2),
            });
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self
            .clipboard
            .source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
        {
            self.clipboard.source = None;
            self.clipboard.bytes = Arc::new(Vec::new());
            self.clipboard.copies.clear();
            if self.clipboard.png {
                self.exit = true;
            }
        }
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}
