use crate::*;
impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        scale: i32,
    ) {
        if let Some(canvas) = self
            .canvases
            .iter_mut()
            .find(|c| c.layer.wl_surface() == surface && c.fractional.is_none())
        {
            if self.initialized && canvas.scale != scale as f32 {
                self.exit = true;
            } else {
                canvas.scale = scale.max(1) as f32;
                if canvas.viewport.is_none() {
                    canvas.layer.wl_surface().set_buffer_scale(scale.max(1));
                }
            }
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        t: wl_output::Transform,
    ) {
        let _ = t; // Normalized source pixels and normal EGL buffer orientation.
    }
    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(c) = self
            .canvases
            .iter_mut()
            .find(|c| c.layer.wl_surface() == surface)
        {
            c.first_callback = true;
            c.pending_frame = false;
        }
        if !self.ready && self.canvases.iter().all(|c| c.first_callback) {
            self.ready = true;
            if emit(&EditorCommand::Ready).is_err() {
                self.exit = true;
            }
            eprintln!(
                "Cookie Cutter egui ready elapsed_ms={:.1} outputs={}",
                self.started.elapsed().as_secs_f64() * 1000.0,
                self.canvases.len()
            );
        }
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
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        if self.initialized {
            self.exit = true;
        }
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        if self.initialized {
            self.exit = true;
        }
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.exit = true;
    }
}
impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        config: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(c) = self
            .canvases
            .iter_mut()
            .find(|c| c.layer.wl_surface() == layer.wl_surface())
        {
            if config.new_size != (c.size[0], c.size[1]) {
                self.exit = true;
            } else {
                c.configured = true;
            }
        }
    }
}
impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &XdgWindow) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &XdgWindow,
        config: WindowConfigure,
        _: u32,
    ) {
        if let Some(canvas) = self
            .canvases
            .iter_mut()
            .find(|c| c.layer.wl_surface() == window.wl_surface())
        {
            let suggested = [
                config.new_size.0.map_or(0, |v| v.get()),
                config.new_size.1.map_or(0, |v| v.get()),
            ];
            match shell::configure_state(
                canvas.size,
                suggested,
                config.is_fullscreen(),
                self.dialog_active,
            ) {
                shell::Configure::Wait => canvas.configured = false,
                shell::Configure::Ready => {
                    canvas.configured = true;
                    canvas.dirty = true;
                }
                shell::Configure::Reject => {
                    eprintln!(
                        "Cookie Cutter fullscreen size changed: expected {:?}, received {:?}",
                        canvas.size, suggested
                    );
                    self.exit = true;
                }
            }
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
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(
                self.wl
                    .as_mut()
                    .expect("Wayland handler")
                    .seats
                    .get_keyboard(qh, &seat, None)
                    .expect("keyboard"),
            );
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
                Ok(pointer) => self.pointer = Some(pointer),
                Err(_) => self.exit = true,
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
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
        if cap == Capability::Pointer
            && let Some(p) = self.pointer.take()
        {
            drop(p);
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {
        self.exit = true;
    }
}
impl App {
    pub fn pump_repeat(&mut self) {
        use smithay_client_toolkit::seat::keyboard::RepeatInfo;
        if let Some((event, at)) = &self.repeat
            && *at <= Instant::now()
            && let RepeatInfo::Repeat { rate, .. } = self.repeat_info
        {
            let event = event.clone();
            self.repeat = Some((
                event.clone(),
                Instant::now()
                    + std::time::Duration::from_secs_f64(1. / f64::from(rate.get().min(1000))),
            ));
            self.key(event, true, true);
        }
    }
    fn restore_temporary_select(&mut self) {
        if let Some((_, i, tool, _)) = self.temporary_select.take()
            && let Some(c) = self.canvases.get_mut(i)
        {
            c.toolbar.restore_tool(tool, &mut c.pending_keys);
            c.dirty = true;
        }
    }
    pub(crate) fn key(&mut self, event: KeyEvent, pressed: bool, repeated: bool) {
        if !pressed
            && let Some((codes, _, _)) = &mut self.pending_copy_key
            && codes.contains(&event.raw_code)
        {
            codes.retain(|code| *code != event.raw_code);
            if !codes.is_empty() {
                return;
            }
            let (_, index, command) = self.pending_copy_key.take().unwrap();
            if !self.dialog_active
                && let Some(canvas) = self.canvases.get_mut(index)
                && !canvas.toolbar.has_dialog()
            {
                canvas.pending_keys.push(command);
                canvas.dirty = true;
            }
            return;
        }
        if !pressed
            && self
                .temporary_select
                .as_ref()
                .is_some_and(|(raw_code, _, _, _)| *raw_code == event.raw_code)
        {
            if self
                .temporary_select
                .as_ref()
                .is_some_and(|(_, _, _, start)| select_is_held(start.elapsed()))
            {
                self.restore_temporary_select();
            } else {
                self.temporary_select = None;
            }
            return;
        }
        if self.dialog_active {
            return;
        }
        if let Some(i) = self.focused
            && let Some(c) = self.canvases.get_mut(i)
        {
            if !c.configured {
                return;
            }
            if pressed && event.keysym == Keysym::Escape && c.toolbar.cancel_dialog() {
                c.dirty = true;
                return;
            }
            let dialog = c.toolbar.has_dialog();
            let text_focus = c.context.wants_keyboard_input();
            let action = (!dialog)
                .then(|| {
                    c.toolbar
                        .resolve_shortcut(event.keysym.raw(), self.modifiers, text_focus)
                })
                .flatten();
            let repeatable = action.map_or_else(
                || native_key_repeats(&event, self.modifiers, text_focus),
                crate::shortcuts::repeats,
            );
            if repeated && !repeatable {
                return;
            }
            if pressed && !repeated {
                use smithay_client_toolkit::seat::keyboard::RepeatInfo;
                self.repeat = match self.repeat_info {
                    RepeatInfo::Repeat { delay, .. } if repeatable => Some((
                        event.clone(),
                        Instant::now() + std::time::Duration::from_millis(u64::from(delay)),
                    )),
                    _ => None,
                };
            }
            if pressed && let Some(action) = action {
                use cookie_cutter_core::shortcuts::ShortcutAction;
                let pointer_down = c.canvas_buttons.iter().any(|down| *down)
                    || c.toolbar.dragging_panel()
                    || c.context.input(|input| input.pointer.any_down());
                if pointer_down
                    && (crate::shortcuts::profile(action).is_some() || action == ShortcutAction::Qr)
                {
                    return;
                }
                if action == ShortcutAction::Select {
                    if c.toolbar
                        .tool_enabled(cookie_cutter_core::ToolKind::Pointer)
                        && self.temporary_select.is_none()
                    {
                        self.temporary_select =
                            Some((event.raw_code, i, c.toolbar.tool, Instant::now()));
                        c.toolbar.invoke_shortcut(action, &mut c.pending_keys);
                        c.dirty = true;
                    }
                    return;
                }
                if action == ShortcutAction::Copy {
                    // Copy returns focus to the underlying application. Wait
                    // for the physical key that triggered any configured chord,
                    // even when the keysym/modifiers change before release.
                    if let Some((codes, _, _)) = &mut self.pending_copy_key {
                        if !codes.contains(&event.raw_code) {
                            codes.push(event.raw_code);
                        }
                    } else {
                        self.pending_copy_key = Some((
                            vec![event.raw_code],
                            i,
                            EditorCommand::Finalize {
                                action: cookie_cutter_editor_protocol::EditorAction::Copy,
                                save_path: None,
                            },
                        ));
                    }
                    return;
                }
                c.toolbar.invoke_shortcut(action, &mut c.pending_keys);
                if c.toolbar.has_dialog() {
                    self.pending_copy_key = None;
                }
                c.dirty = true;
                return;
            }
            if pressed
                && text_focus
                && self.modifiers.ctrl
                && !self.modifiers.alt
                && !self.modifiers.mac_cmd
            {
                match event.keysym {
                    Keysym::c | Keysym::C => {
                        c.events.push(egui::Event::Copy);
                        c.dirty = true;
                        return;
                    }
                    Keysym::x | Keysym::X => {
                        c.events.push(egui::Event::Cut);
                        c.dirty = true;
                        return;
                    }
                    Keysym::v | Keysym::V => {
                        self.clipboard.load(i);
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
                Keysym::Tab => Some(egui::Key::Tab),
                Keysym::a | Keysym::A => Some(egui::Key::A),
                Keysym::z | Keysym::Z => Some(egui::Key::Z),
                Keysym::y | Keysym::Y => Some(egui::Key::Y),
                Keysym::c | Keysym::C => Some(egui::Key::C),
                Keysym::v | Keysym::V => Some(egui::Key::V),
                Keysym::x | Keysym::X => Some(egui::Key::X),
                _ => None,
            };
            if let Some(key) = key {
                c.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: repeated,
                    modifiers: self.modifiers,
                });
            }
            if pressed
                && !self.modifiers.ctrl
                && !self.modifiers.alt
                && !self.modifiers.mac_cmd
                && let Some(text) = event.utf8.filter(|s| !s.chars().any(char::is_control))
            {
                c.events.push(egui::Event::Text(text));
            }
            c.dirty = true;
        }
    }
}
impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        s: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.focused = self.canvases.iter().position(|c| c.layer.wl_surface() == s);
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.restore_temporary_select();
        self.focused = None;
        self.pending_copy_key = None;
        self.repeat = None;
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        e: KeyEvent,
    ) {
        self.clipboard.serial = serial;
        self.key(e, true, false);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        e: KeyEvent,
    ) {
        self.key(e, true, true);
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        e: KeyEvent,
    ) {
        if self
            .repeat
            .as_ref()
            .is_some_and(|(key, _)| key.raw_code == e.raw_code)
        {
            self.repeat = None;
        }
        self.key(e, false, false);
    }
    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        info: smithay_client_toolkit::seat::keyboard::RepeatInfo,
    ) {
        self.repeat_info = info;
        self.repeat = None;
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        m: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.repeat = None;
        self.update_keys(egui::Modifiers {
            alt: m.alt,
            ctrl: m.ctrl,
            shift: m.shift,
            mac_cmd: m.logo,
            command: m.ctrl,
        });
    }
}
impl App {
    pub(crate) fn update_keys(&mut self, modifiers: egui::Modifiers) {
        if self.modifiers == modifiers {
            return;
        }
        self.modifiers = modifiers;
        for canvas in &mut self.canvases {
            if canvas.canvas_buttons.iter().any(|down| *down)
                && !canvas.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::PointerMoved(_)
                            | egui::Event::PointerButton { .. }
                            | egui::Event::PointerGone
                    )
                })
                && let Some(pos) = canvas.context.pointer_hover_pos()
            {
                // Re-evaluate snapping immediately when Shift changes, even
                // without another compositor pointer-motion event.
                canvas.events.push(egui::Event::PointerMoved(pos));
                canvas.dirty = true;
            }
        }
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
        if self.dialog_active {
            return;
        }
        for e in events {
            if let PointerEventKind::Press { serial, .. } = e.kind {
                self.clipboard.serial = serial;
            }
            let Some(c) = self
                .canvases
                .iter_mut()
                .find(|c| c.configured && c.layer.wl_surface() == &e.surface)
            else {
                continue;
            };
            let pos = Pos2::new(e.position.0 as f32, e.position.1 as f32);
            match e.kind {
                PointerEventKind::Enter { .. } => {
                    c.hovered = true;
                    self.cursor_icon = None;
                    c.events.push(egui::Event::PointerMoved(pos));
                }
                PointerEventKind::Motion { .. } => c.events.push(egui::Event::PointerMoved(pos)),
                PointerEventKind::Leave { .. } => {
                    c.hovered = false;
                    c.events.push(egui::Event::PointerGone);
                }
                PointerEventKind::Press { button, .. }
                | PointerEventKind::Release { button, .. } => {
                    if let Some(action) = mouse_history_shortcut(button) {
                        if matches!(e.kind, PointerEventKind::Press { .. }) {
                            c.pending_keys
                                .push(EditorCommand::InvokeShortcut { action });
                            c.dirty = true;
                        }
                        continue;
                    }
                    c.events.push(egui::Event::PointerButton {
                        pos,
                        button: match button {
                            0x110 => egui::PointerButton::Primary,
                            0x111 => egui::PointerButton::Secondary,
                            0x112 => egui::PointerButton::Middle,
                            _ => continue,
                        },
                        pressed: matches!(e.kind, PointerEventKind::Press { .. }),
                        modifiers: self.modifiers,
                    });
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let wheel_steps = |axis: smithay_client_toolkit::seat::pointer::AxisScroll| {
                        if axis.value120 != 0 {
                            axis.value120 as f32 / 120.
                        } else {
                            axis.discrete as f32
                        }
                    };
                    let steps = Vec2::new(wheel_steps(horizontal), wheel_steps(vertical));
                    let (unit, delta) = if steps != Vec2::ZERO {
                        (egui::MouseWheelUnit::Line, -steps)
                    } else {
                        (
                            egui::MouseWheelUnit::Point,
                            Vec2::new(-horizontal.absolute as f32, -vertical.absolute as f32),
                        )
                    };
                    c.events.push(egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers: self.modifiers,
                    });
                }
            }
            c.dirty = true;
        }
    }
}
delegate_registry!(App);
impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.wl.as_mut().expect("Wayland handler").registry
    }
    registry_handlers![OutputState, SeatState];
}
smithay_client_toolkit::delegate_dispatch2!(App);

impl smithay_client_toolkit::shm::ShmHandler for App {
    fn shm_state(&mut self) -> &mut smithay_client_toolkit::shm::Shm {
        &mut self.wl.as_mut().expect("Wayland handler").shm
    }
}

pub fn set_cursor(
    pointer: &smithay_client_toolkit::seat::pointer::ThemedPointer<()>,
    connection: &Connection,
    icon: egui::CursorIcon,
) {
    use egui::CursorIcon as E;
    use smithay_client_toolkit::seat::pointer::CursorIcon as W;
    let cursor = match icon {
        E::None => {
            let _ = pointer.hide_cursor();
            return;
        }
        E::PointingHand => W::Pointer,
        E::Text => W::Text,
        E::VerticalText => W::VerticalText,
        E::Crosshair => W::Crosshair,
        E::Grab => W::Grab,
        E::Grabbing => W::Grabbing,
        E::Move => W::Move,
        E::ResizeHorizontal | E::ResizeColumn => W::EwResize,
        E::ResizeVertical | E::ResizeRow => W::NsResize,
        E::ResizeNeSw => W::NeswResize,
        E::ResizeNwSe => W::NwseResize,
        E::Wait => W::Wait,
        E::Progress => W::Progress,
        E::NotAllowed => W::NotAllowed,
        _ => W::Default,
    };
    let _ = pointer.set_cursor(connection, cursor);
}

// Select immediately on press; a tap keeps it, while a hold restores the old tool.
fn select_is_held(elapsed: std::time::Duration) -> bool {
    elapsed >= std::time::Duration::from_millis(250)
}

pub(crate) fn mouse_history_shortcut(
    button: u32,
) -> Option<cookie_cutter_core::shortcuts::ShortcutAction> {
    use cookie_cutter_core::shortcuts::ShortcutAction;
    match button {
        0x113 | 0x116 => Some(ShortcutAction::Undo), // BTN_SIDE / BTN_BACK
        0x114 | 0x115 => Some(ShortcutAction::Redo), // BTN_EXTRA / BTN_FORWARD
        _ => None,
    }
}

fn native_key_repeats(event: &KeyEvent, modifiers: egui::Modifiers, text_focus: bool) -> bool {
    text_focus
        && (matches!(
            event.keysym,
            Keysym::Left
                | Keysym::Right
                | Keysym::Up
                | Keysym::Down
                | Keysym::BackSpace
                | Keysym::Delete
                | Keysym::Home
                | Keysym::End
                | Keysym::Page_Up
                | Keysym::Page_Down
        ) || (!modifiers.ctrl
            && !modifiers.alt
            && !modifiers.mac_cmd
            && event
                .utf8
                .as_ref()
                .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))))
}

#[cfg(test)]
mod select_tests {
    use super::*;

    #[test]
    fn tap_and_hold_have_distinct_release_behavior() {
        use std::time::Duration;
        assert!(!super::select_is_held(Duration::from_millis(249)));
        assert!(super::select_is_held(Duration::from_millis(250)));
        assert!(super::select_is_held(Duration::from_secs(2)));
    }

    #[test]
    fn mouse_history_buttons_are_semantic_actions() {
        use cookie_cutter_core::shortcuts::ShortcutAction;
        for button in [0x113, 0x116] {
            assert_eq!(mouse_history_shortcut(button), Some(ShortcutAction::Undo));
        }
        for button in [0x114, 0x115] {
            assert_eq!(mouse_history_shortcut(button), Some(ShortcutAction::Redo));
        }
        assert_eq!(mouse_history_shortcut(0x110), None);
    }

    #[test]
    fn native_repeats_stay_with_text_fields() {
        for (keysym, utf8) in [
            (Keysym::Left, None),
            (Keysym::Delete, None),
            (Keysym::w, Some("w")),
        ] {
            let event = KeyEvent {
                time: 0,
                raw_code: 17,
                keysym,
                utf8: utf8.map(str::to_owned),
            };
            assert!(native_key_repeats(&event, egui::Modifiers::NONE, true));
            assert!(!native_key_repeats(&event, egui::Modifiers::NONE, false));
        }
        let event = KeyEvent {
            time: 0,
            raw_code: 28,
            keysym: Keysym::Return,
            utf8: Some("\n".into()),
        };
        assert!(!native_key_repeats(&event, egui::Modifiers::NONE, true));
    }
}
