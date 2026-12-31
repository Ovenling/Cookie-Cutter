//! Managed ICCCM toplevel. Window managers provide placement, decorations,
//! desktop switching, resize and close requests. egui owns the settings view.
use super::{App, Pos2, Result, chrome, clipboard};
use crate::x11::{self, Keys};
use ovenling_x11::{
    Desktop,
    x11rb::{
        CURRENT_TIME,
        connection::Connection,
        properties::WmSizeHints,
        protocol::{Event, xproto::*},
        wrapper::ConnectionExt as _,
    },
};

pub(super) struct Host {
    pub display: Desktop,
    pub id: Window,
    keys: Keys,
    delete: Atom,
    protocols: Atom,
    extents: Atom,
    frame: [u32; 4],
    pub pixels: [u32; 2],
    grabbed: bool,
    current_cursor: Option<egui::CursorIcon>,
    queued: Option<Event>,
}

impl Host {
    pub fn new(app: &mut App) -> Result<Self> {
        let d = Desktop::connect()?;
        let id = d.generate_id()?;
        let keys = Keys::new(&d)?;
        let protocols = d.atom("WM_PROTOCOLS")?;
        let delete = d.atom("WM_DELETE_WINDOW")?;
        let extents = d.atom("_NET_FRAME_EXTENTS")?;
        let scale = d.scale() as f32;
        app.scale = scale;
        app.clipboard = clipboard::Clipboard::x11();
        let size = app
            .size
            .map(|p| ((p as f32 * scale).round() as u32).clamp(1, 32767) as u16);
        let events = EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW
            | EventMask::FOCUS_CHANGE
            | EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE;
        d.create_window(
            0,
            id,
            d.root,
            0,
            0,
            size[0],
            size[1],
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(d.screen().black_pixel)
                .event_mask(events),
        )?
        .check()?;
        let title = b"Cookie Cutter Settings";
        let mode = PropMode::REPLACE;
        d.change_property8(mode, id, AtomEnum::WM_NAME, AtomEnum::STRING, title)?;
        d.change_property8(
            mode,
            id,
            d.atom("_NET_WM_NAME")?,
            d.atom("UTF8_STRING")?,
            title,
        )?;
        d.change_property8(
            mode,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"ing.ovenl.cookie_cutter.settings\0ing.ovenl.cookie_cutter.settings\0",
        )?;
        d.change_property32(mode, id, protocols, AtomEnum::ATOM, &[delete])?;
        d.change_property32(
            mode,
            id,
            d.atom("_NET_WM_PID")?,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )?;
        let pixels = size.map(u32::from);
        let (size, rgba) = chrome::icon();
        let mut icon = size.to_vec();
        icon.extend(
            rgba.chunks_exact(4)
                .map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]])),
        );
        d.change_property32(mode, id, d.atom("_NET_WM_ICON")?, AtomEnum::CARDINAL, &icon)?;
        WmSizeHints {
            min_size: Some(((720. * scale).round() as i32, (520. * scale).round() as i32)),
            ..Default::default()
        }
        .set_normal_hints(&*d, id)?;
        d.map_window(id)?.check()?;
        Ok(Self {
            display: d,
            id,
            keys,
            delete,
            protocols,
            extents,
            frame: [0; 4],
            pixels,
            grabbed: false,
            current_cursor: None,
            queued: None,
        })
    }
    pub fn geometry(&self, input: &mut egui::RawInput, scale: f32) {
        let [w, h] = self.pixels.map(|p| p as f32 / scale);
        let [l, r, t, b] = self.frame.map(|p| p as f32 / scale);
        let viewport = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.inner_rect = Some(egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(w, h)));
        viewport.outer_rect = Some(egui::Rect::from_min_max(
            Pos2::new(-l, -t),
            Pos2::new(w + r, h + b),
        ));
        input.screen_rect = viewport.inner_rect;
    }
    pub fn recording(&mut self, recording: bool) -> Result<()> {
        if recording == self.grabbed {
            return Ok(());
        }
        if recording {
            self.grabbed = self
                .display
                .grab_keyboard(
                    false,
                    self.id,
                    CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?
                .status
                == GrabStatus::SUCCESS;
        } else {
            self.display.ungrab_keyboard(CURRENT_TIME)?;
            self.display.flush()?;
            self.grabbed = false;
        }
        Ok(())
    }
    pub fn cursor(&mut self, icon: egui::CursorIcon) -> Result<()> {
        if self.current_cursor != Some(icon) {
            x11::cursor(&self.display, self.id, icon)?;
            self.current_cursor = Some(icon);
        }
        Ok(())
    }
    pub fn pending(&mut self) -> Result<bool> {
        if self.queued.is_none() {
            self.queued = self.display.poll_for_event()?;
        }
        Ok(self.queued.is_some())
    }
    pub fn dispatch(&mut self, app: &mut App) -> Result<()> {
        for _ in 0..512 {
            if !self.pending()? {
                break;
            }
            let event = self.queued.take().unwrap();
            let pos =
                |x: i16, y: i16| Pos2::new(f32::from(x) / app.scale, f32::from(y) / app.scale);
            match event {
                Event::MapNotify(_) => app.configured = true,
                Event::ConfigureNotify(e) => {
                    self.pixels = [u32::from(e.width), u32::from(e.height)];
                    app.size = [e.width, e.height]
                        .map(|p| (f32::from(p) / app.scale).round().max(1.) as u32);
                }
                Event::PropertyNotify(e) if e.atom == self.extents => {
                    let frame = self.display.property32(
                        self.id,
                        self.extents,
                        AtomEnum::CARDINAL.into(),
                        4,
                    )?;
                    self.frame = frame.try_into().unwrap_or_default();
                    app.view.server_frame = self.frame[2] > 0;
                }
                Event::ClientMessage(e)
                    if e.type_ == self.protocols
                        && e.format == 32
                        && e.data.as_data32()[0] == self.delete =>
                {
                    app.view.request_close()
                }
                Event::FocusIn(e) | Event::FocusOut(e) if e.mode == NotifyMode::NORMAL => {
                    app.focused = matches!(event, Event::FocusIn(_));
                    if !app.focused {
                        self.recording(false)?;
                        app.modifiers = Default::default();
                        self.keys.down.fill(false);
                    }
                    app.events.push(egui::Event::WindowFocused(app.focused));
                }
                Event::MappingNotify(_) => self.keys.remap(&self.display)?,
                Event::KeyPress(e) | Event::KeyRelease(e) => {
                    let pressed = matches!(event, Event::KeyPress(_));
                    let (key, base, mods, repeated) = self.keys.translate(e, pressed);
                    app.modifiers = mods;
                    app.shortcut_base = Some(base);
                    app.key(key, pressed, repeated);
                }
                Event::ButtonPress(e) | Event::ButtonRelease(e) => {
                    let point = pos(e.event_x, e.event_y);
                    app.modifiers = x11::modifiers(e.state);
                    let pressed = matches!(event, Event::ButtonPress(_));
                    app.events.push(egui::Event::PointerMoved(point));
                    if let Some(input) = x11::button_event(e.detail, pressed, point, app.modifiers)
                    {
                        app.events.push(input);
                    }
                }
                Event::MotionNotify(e) => {
                    app.modifiers = x11::modifiers(e.state);
                    app.events
                        .push(egui::Event::PointerMoved(pos(e.event_x, e.event_y)));
                }
                Event::EnterNotify(e) => app
                    .events
                    .push(egui::Event::PointerMoved(pos(e.event_x, e.event_y))),
                Event::LeaveNotify(_) => app.events.push(egui::Event::PointerGone),
                Event::Expose(_) => {}
                Event::DestroyNotify(_) => {
                    app.exit = true;
                    break;
                }
                _ => continue,
            }
            app.dirty = true;
        }
        Ok(())
    }
}
