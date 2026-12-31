//! Ordinary Wayland toplevel input, resize and scale lifecycle.
use super::*;

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        factor: i32,
    ) {
        if self._fractional.is_none() {
            self.scale = factor.max(1) as f32;
            self.dirty = true;
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.pending_frame = false;
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}
impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.wl.as_mut().expect("Wayland handler").outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.view.request_close();
        self.dirty = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        config: WindowConfigure,
        _: u32,
    ) {
        self.view.server_frame = !config.is_fullscreen()
            && config.decoration_mode
                == smithay_client_toolkit::shell::xdg::window::DecorationMode::Server;
        self.size = [
            config.new_size.0.map_or(self.size[0], |v| v.get()),
            config.new_size.1.map_or(self.size[1], |v| v.get()),
        ];
        self.configured = true;
        self.dirty = true;
    }
}
impl ActivationHandler for App {
    type RequestUdata = ();
    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        if let Some(activation) = &self.activation {
            activation.activate::<Self>(
                self.wl
                    .as_ref()
                    .expect("Wayland handler")
                    .window
                    .wl_surface(),
                token,
            );
        }
    }
}
impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.wl.as_mut().expect("Wayland handler").seats
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.clipboard.seat(qh, &seat);
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        self.clipboard.seat(qh, &seat);
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            match self
                .wl
                .as_mut()
                .expect("Wayland handler")
                .seats
                .get_keyboard(qh, &seat, None)
            {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(error) => self.view.notice = format!("Keyboard unavailable: {error}"),
            }
        }
        if cap == Capability::Pointer
            && self.pointer.is_none()
            && let Some(surface) = self.cursor_surface.take()
        {
            let wl = self.wl.as_mut().expect("Wayland handler");
            match wl.seats.get_pointer_with_theme::<Self, ()>(
                qh,
                &seat,
                wl.shm.wl_shm(),
                surface,
                Default::default(),
            ) {
                Ok(pointer) => {
                    self.pointer = Some(pointer);
                    self.pointer_seat = Some(seat);
                }
                Err(error) => self.view.notice = format!("Pointer unavailable: {error}"),
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
            self.shortcut_keymap = None;
            self.shortcut_layout = 0;
            self.repeat = None;
        }
        if cap == Capability::Pointer {
            self.pointer = None;
            self.pointer_seat = None;
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}
impl App {
    pub fn key(&mut self, event: KeyEvent, pressed: bool, repeat: bool) {
        if !self.focused {
            return;
        }
        // xx-hotkey-v1 matches the first shift level and checks Shift separately.
        // Keep the effective symbol for shortcuts local to the editor.
        let mut keysym = if self.view.recording_global_shortcut() {
            self.shortcut_base.unwrap_or(event.keysym)
        } else {
            event.keysym
        };
        if self.view.recording_global_shortcut()
            && let Some(keymap) = &self.shortcut_keymap
            && let Some(code) = event.raw_code.checked_add(8)
            && let Some(base) = keymap
                .key_get_syms_by_level(xkbcommon::xkb::Keycode::new(code), self.shortcut_layout, 0)
                .first()
        {
            keysym = *base;
        }
        if self
            .view
            .capture_shortcut_key(keysym.raw(), self.modifiers, pressed, repeat)
        {
            self.repeat = None;
            self.dirty = true;
            return;
        }
        if pressed && self.modifiers.ctrl {
            match event.keysym {
                Keysym::c | Keysym::C => {
                    self.events.push(egui::Event::Copy);
                    self.dirty = true;
                    return;
                }
                Keysym::x | Keysym::X => {
                    self.events.push(egui::Event::Cut);
                    self.dirty = true;
                    return;
                }
                Keysym::v | Keysym::V => {
                    self.clipboard.load(0);
                    self.dirty = true;
                    return;
                }
                _ => {}
            }
        }
        let key = match event.keysym {
            Keysym::BackSpace => Some(egui::Key::Backspace),
            Keysym::Delete => Some(egui::Key::Delete),
            Keysym::Up => Some(egui::Key::ArrowUp),
            Keysym::Down => Some(egui::Key::ArrowDown),
            Keysym::Left => Some(egui::Key::ArrowLeft),
            Keysym::Right => Some(egui::Key::ArrowRight),
            Keysym::Home => Some(egui::Key::Home),
            Keysym::End => Some(egui::Key::End),
            Keysym::Page_Up => Some(egui::Key::PageUp),
            Keysym::Page_Down => Some(egui::Key::PageDown),
            Keysym::Escape => Some(egui::Key::Escape),
            Keysym::Return | Keysym::KP_Enter => Some(egui::Key::Enter),
            Keysym::Tab | Keysym::ISO_Left_Tab => Some(egui::Key::Tab),
            Keysym::space => Some(egui::Key::Space),
            Keysym::f | Keysym::F => Some(egui::Key::F),
            Keysym::a | Keysym::A => Some(egui::Key::A),
            Keysym::z | Keysym::Z => Some(egui::Key::Z),
            Keysym::y | Keysym::Y => Some(egui::Key::Y),
            Keysym::s | Keysym::S => Some(egui::Key::S),
            _ => None,
        };
        if let Some(key) = key {
            self.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat,
                modifiers: self.modifiers,
            });
        }
        if pressed
            && !self.modifiers.ctrl
            && !self.modifiers.alt
            && !self.modifiers.mac_cmd
            && let Some(text) = event.utf8.filter(|s| !s.chars().any(char::is_control))
        {
            self.events.push(egui::Event::Text(text));
        }
        self.dirty = true;
    }
}
impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if self
            .wl
            .as_ref()
            .expect("Wayland handler")
            .window
            .wl_surface()
            == surface
        {
            self.focused = true;
            self.events.push(egui::Event::WindowFocused(true));
            self.dirty = true;
        }
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.focused = false;
        self.repeat = None;
        self.modifiers = Default::default();
        self.events.push(egui::Event::WindowFocused(false));
        self.dirty = true;
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.clipboard.serial = serial;
        let repeatable = matches!(
            event.keysym,
            Keysym::Left
                | Keysym::Right
                | Keysym::Up
                | Keysym::Down
                | Keysym::BackSpace
                | Keysym::Delete
        ) || (!self.modifiers.ctrl
            && !self.modifiers.alt
            && !self.modifiers.mac_cmd
            && event
                .utf8
                .as_ref()
                .is_some_and(|t| !t.chars().any(char::is_control)));
        self.repeat = match self.repeat_info {
            RepeatInfo::Repeat { delay, .. } if repeatable => Some((
                event.clone(),
                Instant::now() + Duration::from_millis(u64::from(delay)),
            )),
            _ => None,
        };
        self.key(event, true, false);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(event, true, true);
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if self
            .repeat
            .as_ref()
            .is_some_and(|(e, _)| e.raw_code == event.raw_code)
        {
            self.repeat = None;
        }
        self.key(event, false, false);
    }
    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        self.repeat_info = info;
        self.repeat = None;
    }
    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        keymap: smithay_client_toolkit::seat::keyboard::Keymap<'_>,
    ) {
        use xkbcommon::xkb;
        if cookie_cutter_daemon::config::global_shortcuts_supported() {
            self.shortcut_keymap = xkb::Keymap::new_from_string(
                &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
                keymap.as_string(),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            );
        }
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        m: Modifiers,
        _: RawModifiers,
        layout: u32,
    ) {
        self.shortcut_layout = layout;
        self.modifiers = egui::Modifiers {
            alt: m.alt,
            ctrl: m.ctrl,
            shift: m.shift,
            mac_cmd: m.logo,
            command: m.ctrl,
        };
        self.repeat = None;
    }
}
impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface
                != self
                    .wl
                    .as_ref()
                    .expect("Wayland handler")
                    .window
                    .wl_surface()
            {
                continue;
            }
            let pos = Pos2::new(event.position.0 as f32, event.position.1 as f32);
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.events.push(egui::Event::PointerMoved(pos))
                }
                PointerEventKind::Leave { .. } => self.events.push(egui::Event::PointerGone),
                PointerEventKind::Press { button, serial, .. }
                | PointerEventKind::Release { button, serial, .. } => {
                    self.clipboard.serial = serial;
                    // The slim in-window title strip supports native dragging.
                    if matches!(event.kind, PointerEventKind::Press { .. })
                        && button == 0x110
                        && pos.y < 36.
                        && pos.x < 480.
                        && let Some(seat) = &self.pointer_seat
                    {
                        self.wl
                            .as_ref()
                            .expect("Wayland handler")
                            .window
                            .move_(seat, serial);
                    } else if let Some(button) = match button {
                        0x110 => Some(egui::PointerButton::Primary),
                        0x111 => Some(egui::PointerButton::Secondary),
                        0x112 => Some(egui::PointerButton::Middle),
                        _ => None,
                    } {
                        self.events.push(egui::Event::PointerButton {
                            pos,
                            button,
                            pressed: matches!(event.kind, PointerEventKind::Press { .. }),
                            modifiers: self.modifiers,
                        });
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => self.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(-horizontal.absolute as f32, -vertical.absolute as f32),
                    modifiers: self.modifiers,
                }),
            }
            self.dirty = true;
        }
    }
}
impl wayland_client::Dispatch<Fractional, ()> for App {
    fn event(
        state: &mut Self,
        _: &Fractional,
        event: wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::Event::PreferredScale { scale } = event { state.scale = (scale as f32 / 120.).clamp(0.25, 8.); state.dirty = true; }
    }
}
impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.wl.as_mut().expect("Wayland handler").registry
    }
    registry_handlers![OutputState, SeatState];
}
smithay_client_toolkit::delegate_dispatch2!(App);
delegate_registry!(App);
impl smithay_client_toolkit::shm::ShmHandler for App {
    fn shm_state(&mut self) -> &mut smithay_client_toolkit::shm::Shm {
        &mut self.wl.as_mut().expect("Wayland handler").shm
    }
}
wayland_client::delegate_noop!(App: ignore Viewporter);
wayland_client::delegate_noop!(App: ignore Viewport);
wayland_client::delegate_noop!(App: ignore FractionalManager);
