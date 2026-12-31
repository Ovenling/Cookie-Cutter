//! X11 events use physical pixels in one coordinate system across all outputs.
//! Keep selection, tools, and export in the same editor as on Wayland.
use crate::{
    App, CanvasOutput, EditorCommand, KeyEvent, Keysym, Pos2, Result, Vec2, emit, handlers, shell,
};
use ovenling_x11::{
    Desktop, Keyboard, Monitor, Rect, Surface,
    x11rb::{
        CURRENT_TIME, NONE,
        connection::Connection,
        protocol::{Event, xkb, xproto::*},
        wrapper::ConnectionExt as _,
    },
};
use std::time::{Duration, Instant};

pub(crate) struct Keys {
    map: Keyboard,
    pub down: [bool; 256],
}

pub(crate) fn modifiers(mask: KeyButMask) -> egui::Modifiers {
    let ctrl = mask.contains(KeyButMask::CONTROL);
    egui::Modifiers {
        alt: mask.contains(KeyButMask::MOD1),
        shift: mask.contains(KeyButMask::SHIFT),
        ctrl,
        mac_cmd: mask.contains(KeyButMask::MOD4),
        command: ctrl,
    }
}
impl Keys {
    pub fn new(d: &Desktop) -> Result<Self> {
        if xkb::use_extension(&**d, 1, 0)?.reply()?.supported {
            let flag = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
            xkb::per_client_flags(
                &**d,
                xkb::ID::USE_CORE_KBD.into(),
                flag,
                flag,
                Default::default(),
                Default::default(),
                Default::default(),
            )?
            .reply()?;
        }
        Ok(Self {
            map: Keyboard::load(d)?,
            down: [false; 256],
        })
    }
    pub fn remap(&mut self, d: &Desktop) -> Result<()> {
        self.map = Keyboard::load(d)?;
        Ok(())
    }
    pub fn translate(
        &mut self,
        e: KeyPressEvent,
        pressed: bool,
    ) -> (KeyEvent, Keysym, egui::Modifiers, bool) {
        let was_down = std::mem::replace(&mut self.down[e.detail as usize], pressed);
        let keysym = self.map.symbol(e.detail, e.state);
        let base = self
            .map
            .symbol(e.detail, KeyButMask::from(u16::from(e.state) & (3 << 13)));
        let mut mods = modifiers(e.state);
        match keysym {
            Keysym::Control_L | Keysym::Control_R => {
                mods.ctrl = pressed;
                mods.command = pressed;
            }
            Keysym::Alt_L | Keysym::Alt_R => mods.alt = pressed,
            Keysym::Super_L | Keysym::Super_R => mods.mac_cmd = pressed,
            Keysym::Shift_L | Keysym::Shift_R => mods.shift = pressed,
            _ => {}
        }
        let utf8 = keysym.key_char().map(|ch| ch.to_string());
        (
            KeyEvent {
                time: e.time,
                raw_code: u32::from(e.detail.saturating_sub(8)),
                keysym,
                utf8,
            },
            base,
            mods,
            pressed && was_down,
        )
    }
}

pub(crate) fn button_event(
    button: u8,
    pressed: bool,
    pos: Pos2,
    modifiers: egui::Modifiers,
) -> Option<egui::Event> {
    use egui::PointerButton::*;
    let button = match button {
        1 => Primary,
        2 => Middle,
        3 => Secondary,
        8 => Extra1,
        9 => Extra2,
        4..=7 if pressed => {
            let delta = match button {
                4 => Vec2::Y,
                5 => -Vec2::Y,
                6 => Vec2::X,
                _ => -Vec2::X,
            };
            return Some(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta,
                modifiers,
            });
        }
        _ => return None,
    };
    Some(egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    })
}

/// Core cursor font glyphs work even when the session lacks an Xcursor theme.
pub(crate) fn cursor(d: &Desktop, id: Window, icon: egui::CursorIcon) -> Result<()> {
    use egui::CursorIcon as E;
    let glyph = match icon {
        E::PointingHand => 60,
        E::Text | E::VerticalText => 152,
        E::Crosshair => 34,
        E::Grab | E::Grabbing => 58,
        E::Move | E::AllScroll => 52,
        E::ResizeHorizontal | E::ResizeColumn => 108,
        E::ResizeVertical | E::ResizeRow => 116,
        E::ResizeNeSw => 136,
        E::ResizeNwSe => 134,
        E::Wait | E::Progress => 150,
        E::NotAllowed => 88,
        _ => 68,
    };
    let id_cursor = d.generate_id()?;
    if icon == E::None {
        // Blank 1x1 mask. Brush/rotation previews paint their own cursor.
        let bitmap = d.generate_id()?;
        let gc = d.generate_id()?;
        d.create_pixmap(1, bitmap, d.root, 1, 1)?;
        d.create_gc(gc, bitmap, &CreateGCAux::new().foreground(0))?;
        d.poly_fill_rectangle(
            bitmap,
            gc,
            &[Rectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }],
        )?;
        d.create_cursor(id_cursor, bitmap, bitmap, 0, 0, 0, 0, 0, 0, 0, 0)?;
        d.free_gc(gc)?;
        d.free_pixmap(bitmap)?;
    } else {
        let font = d.generate_id()?;
        d.open_font(font, b"cursor")?;
        d.create_glyph_cursor(
            id_cursor,
            font,
            font,
            glyph,
            glyph + 1,
            0,
            0,
            0,
            65535,
            65535,
            65535,
        )?;
        d.close_font(font)?;
    }
    d.change_window_attributes(id, &ChangeWindowAttributesAux::new().cursor(id_cursor))?;
    d.free_cursor(id_cursor)?;
    d.flush()?;
    Ok(())
}

pub(crate) struct Host {
    pub display: Desktop,
    pub monitors: Vec<Monitor>,
    keys: Keys,
    window: Option<Window>,
    keyboard: bool,
    pointer: bool,
    shown: Instant,
    drag: Option<usize>,
    queued: Option<Event>,
}

impl Host {
    pub fn new() -> Result<Self> {
        let d = Desktop::connect()?;
        d.watch_monitors()?;
        let monitors = d.monitors()?;
        let keys = Keys::new(&d)?;
        Ok(Self {
            display: d,
            monitors,
            keys,
            window: None,
            keyboard: false,
            pointer: false,
            shown: Instant::now(),
            drag: None,
            queued: None,
        })
    }
    pub fn canvas(&self, placement: &CanvasOutput) -> Result<Surface> {
        let bounds = placement.logical_rect;
        let rect = Rect {
            x: bounds.min.x.round() as i32,
            y: bounds.min.y.round() as i32,
            width: bounds.width().round() as u32,
            height: bounds.height().round() as u32,
        };
        if !self
            .monitors
            .iter()
            .any(|m| m.name == placement.output_name && m.rect == rect)
        {
            return Err("X11 capture output changed before presentation".into());
        }
        Ok(Surface::new(
            &self.display,
            rect,
            "ing.ovenl.cookie_cutter.editor",
            "Cookie Cutter",
            false,
        )?)
    }
    pub fn retry(&self) -> bool {
        self.window.is_some() && (!self.keyboard || !self.pointer)
    }
    fn grab(&mut self) -> Result<()> {
        let Some(window) = self.window else {
            return Ok(());
        };
        let d = &self.display;
        // PrintScreen or a WM binding can still own the keyboard while held.
        // Keep displaying the editor and retry until the triggering key is up.
        if !self.keyboard {
            self.keyboard = d
                .grab_keyboard(
                    false,
                    window,
                    CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?
                .status
                == GrabStatus::SUCCESS;
        }
        if !self.pointer {
            self.pointer = d
                .grab_pointer(
                    false,
                    window,
                    EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    NONE,
                    NONE,
                    CURRENT_TIME,
                )?
                .reply()?
                .status
                == GrabStatus::SUCCESS;
        }
        if self.retry() && self.shown.elapsed() > Duration::from_secs(10) {
            return Err("X11 input remained grabbed by another client".into());
        }
        Ok(())
    }
    pub fn show(&mut self, app: &mut App) -> Result<()> {
        for c in &app.canvases {
            if let shell::Surface::X11(surface) = &c.layer {
                surface.show()?;
                self.window.get_or_insert(surface.id);
            }
        }
        self.shown = Instant::now();
        self.grab()?;
        let p = self.display.pointer()?;
        app.focused = Some(0);
        app.cursor_icon = None;
        self.input(app, p.root_x, p.root_y, p.mask, None);
        Ok(())
    }
    pub fn ready(&self, app: &mut App) -> Result<()> {
        self.display.sync()?;
        app.ready = true;
        emit(&EditorCommand::Ready)?;
        eprintln!(
            "Cookie Cutter egui ready elapsed_ms={:.1} outputs={}",
            app.started.elapsed().as_secs_f64() * 1000.,
            app.canvases.len()
        );
        Ok(())
    }
    pub fn hide(&mut self, app: &App) -> Result<()> {
        let d = &self.display;
        if self.keyboard {
            d.ungrab_keyboard(CURRENT_TIME)?;
        }
        if self.pointer {
            d.ungrab_pointer(CURRENT_TIME)?;
        }
        self.pointer = false;
        self.keyboard = false;
        self.window = None;
        self.drag = None;
        self.keys.down.fill(false);
        for c in &app.canvases {
            if let shell::Surface::X11(surface) = &c.layer {
                surface.hide()?;
            }
        }
        d.flush()?;
        Ok(())
    }
    pub fn cursor(&self, icon: egui::CursorIcon) -> Result<()> {
        if let Some(id) = self.window {
            cursor(&self.display, id, icon)?;
        }
        Ok(())
    }
    fn input(
        &mut self,
        app: &mut App,
        x: i16,
        y: i16,
        state: KeyButMask,
        button: Option<(u8, bool)>,
    ) {
        let (x, y) = (i32::from(x), i32::from(y));
        let under = self
            .monitors
            .iter()
            .find(|m| m.rect.contains(x, y))
            .and_then(|m| app.canvases.iter().position(|c| c.name == m.name));
        let index = self.drag.or(under);
        let mods = modifiers(state);
        app.update_keys(mods);
        for (i, canvas) in app.canvases.iter_mut().enumerate() {
            if Some(i) != index && canvas.hovered {
                canvas.hovered = false;
                canvas.events.push(egui::Event::PointerGone);
                canvas.dirty = true;
            }
        }
        let Some(index) = index else {
            return;
        };
        let canvas = &mut app.canvases[index];
        app.focused = Some(index);
        canvas.hovered = true;
        canvas.dirty = true;
        let origin = canvas.placement.logical_rect.min;
        let pos = Pos2::new(x as f32 - origin.x as f32, y as f32 - origin.y as f32);
        canvas.events.push(egui::Event::PointerMoved(pos));
        if let Some((detail, pressed)) = button {
            if detail == 8 || detail == 9 {
                if pressed
                    && let Some(action) =
                        handlers::mouse_history_shortcut(0x113 + u32::from(detail - 8))
                {
                    canvas
                        .pending_keys
                        .push(EditorCommand::InvokeShortcut { action });
                }
            } else if let Some(event) = button_event(detail, pressed, pos, mods) {
                canvas.events.push(event);
            }
            if (1..=3).contains(&detail) {
                self.drag = pressed.then_some(index);
            }
        }
    }
    // Synchronous X11 requests may have already put events into x11rb's
    // queue. Drain them before waiting on the socket or the daemon.
    pub fn pending(&mut self) -> Result<bool> {
        if self.queued.is_none() {
            self.queued = self.display.poll_for_event()?;
        }
        Ok(self.queued.is_some())
    }
    pub fn dispatch(&mut self, app: &mut App) -> Result<()> {
        if self.retry() {
            self.grab()?;
        }
        for _ in 0..512 {
            let Some(event) = (if self.queued.is_some() {
                self.queued.take()
            } else {
                self.display.poll_for_event()?
            }) else {
                break;
            };
            match event {
                Event::RandrNotify(_) | Event::RandrScreenChangeNotify(_) => {
                    if self.display.monitors()? != self.monitors {
                        app.exit = true;
                        break;
                    }
                }
                Event::MappingNotify(_) => self.keys.remap(&self.display)?,
                _ if self.window.is_none() => {}
                Event::Expose(e) => {
                    if let Some(c) = app
                        .canvases
                        .iter_mut()
                        .find(|c| matches!(&c.layer,shell::Surface::X11(s) if s.id==e.window))
                    {
                        c.history = Default::default();
                        c.dirty = true;
                    }
                }
                Event::MotionNotify(e) => self.input(app, e.root_x, e.root_y, e.state, None),
                Event::ButtonPress(e) | Event::ButtonRelease(e) => self.input(
                    app,
                    e.root_x,
                    e.root_y,
                    e.state,
                    Some((e.detail, matches!(event, Event::ButtonPress(_)))),
                ),
                Event::KeyPress(e) | Event::KeyRelease(e) => {
                    let pressed = matches!(event, Event::KeyPress(_));
                    let (key, _, mods, repeat) = self.keys.translate(e, pressed);
                    app.update_keys(mods);
                    app.key(key, pressed, repeat);
                }
                _ => {}
            }
        }
        Ok(())
    }
}
