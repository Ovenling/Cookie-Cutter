//! One native window spans the physical desktop for a capture.
use super::*;
use controller::{ControllerAction, EditorController};
use cookie_cutter_render::preview::{Preview, flatten};
use std::{cell::Cell, io::Write, sync::Arc};

pub(super) struct Canvas {
    pub(super) context: egui::Context,
    pub(super) name: String,
    pub(super) placement: CanvasOutput,
    pub(super) canvas_buttons: [bool; 3],
    pub(super) toolbar: ui::Toolbar,
    pub(super) outgoing: Vec<EditorCommand>,
    hotkeys: Vec<EditorCommand>,
    events: Vec<egui::Event>,
    started: Instant,
    last_click: Option<(u32, Point<GlobalLogical>)>,
    press: Option<Point<GlobalLogical>>,
    target: Rect,
    viewport: [i32; 4],
    imported: bool,
    desktop: [i32; 4],
    active: Bounds,
    monitors: Vec<Bounds>,
    targets: sections::Targets,
    hover: region_hover::Animation,
    padding: padding::Animation,
    source: SourceFrame,
    budget: ImageMemoryBudget,
    lease: ImageMemoryReservation,
    capture: Arc<CapturedOutput>,
    controller: EditorController,
    scene: CanvasState,
    notice: Option<String>,
    preview: Option<Preview>,
    software: Option<Image>,
    texture: Option<gpu::CanvasTexture>,
    config: Config,
    completed: Rc<Cell<bool>>,
    temporary_select: Option<(egui::Key, ToolKind, Instant)>,
}
impl Canvas {
    fn new(
        ctx: &egui::Context,
        mut config: Config,
        import: bool,
        completed: Rc<Cell<bool>>,
    ) -> Result<Self> {
        let desktop = capture::desktop();
        let hold = if import {
            None
        } else {
            delivery::capture_hold(&config)?
        };
        let info = capture::take(&config, import)?;
        drop(hold);
        let [w, h] = info.size;
        let (x, y) = if import {
            (0., 0.)
        } else {
            (f64::from(info.bounds[0]), f64::from(info.bounds[1]))
        };
        let doc = Bounds {
            min: Point::new(x, y),
            max: Point::new(x + f64::from(w), y + f64::from(h)),
        };
        let monitors = if import {
            config.capture.select_all_screens_by_default = true;
            vec![doc]
        } else {
            info.monitors
        };
        let mut controller = EditorController::new_with_capture_regions(&config, monitors.clone())?;
        let targets = sections::Targets::new(info.windows, &monitors, &config);
        controller.set_region_targets(targets.current().to_vec());
        let name = String::from("desktop");
        let placement = CanvasOutput {
            output_name: name.clone(),
            logical_rect: doc,
            document_rect: Some(doc),
        };
        let bootstrap = EditorBootstrap {
            editor: config.editor.clone(),
            pantry: config.pantry.clone(),
            rolling_pin: config.rolling_pin.clone(),
            region_targets: targets.current().to_vec(),
            output_names: vec![name.clone()],
            canvas_outputs: vec![placement.clone()],
            active_tool: controller.active_tool(),
            tool_defaults: config.tools.clone(),
            profiles: config.profiles.tools(),
            save_as: import,
            maximum_frame_bytes: config.limits.maximum_image_memory_bytes(),
        };
        let toolbar = ui::Toolbar::with_qr(&bootstrap, Rc::default());
        let mut hover = region_hover::Animation::default();
        hover.set_duration_ms(config.editor.target_transition_ms);
        hover.set_easing(config.editor.target_transition_easing);
        let snapshot = OutputSnapshot::new(
            &name,
            doc,
            w,
            h,
            Default::default(),
            120,
            Default::default(),
        )?;
        let budget = ImageMemoryBudget::new(bootstrap.maximum_frame_bytes);
        let lease = budget.try_reserve(info.rgba.len() as u64)?;
        let source = SourceFrame {
            width: w,
            height: h,
            pixels: SharedPixels::from_vec(info.rgba)?,
        };
        let image = Image::from_shared_rgba_with_opacity(
            w,
            h,
            source.pixels.clone(),
            !import && monitors.len() == 1,
        )?;
        let capture = Arc::new(CapturedOutput::new(snapshot, image)?);
        let scene = controller
            .presentation_metadata(config.capture.dim_amount, None)
            .into_state(Vec::new());
        Ok(Self {
            context: ctx.clone(),
            name,
            placement,
            canvas_buttons: [false; 3],
            toolbar,
            outgoing: vec![],
            hotkeys: vec![],
            events: vec![],
            started: Instant::now(),
            last_click: None,
            press: None,
            target: Rect::NOTHING,
            viewport: info.bounds,
            imported: import,
            desktop,
            active: info.active,
            monitors,
            targets,
            hover,
            padding: Default::default(),
            source,
            budget,
            lease,
            capture,
            controller,
            scene,
            notice: None,
            preview: None,
            texture: None,
            software: None,
            config,
            completed,
            temporary_select: None,
        })
    }

    fn point(&self, x: f64, y: f64, clamp: bool) -> Option<Point<GlobalLogical>> {
        let pos = Pos2::new(x as f32, y as f32);
        let t = self.target;
        if !clamp && !t.contains(pos) {
            return None;
        }
        let doc = self.capture.snapshot.logical_rect;
        let p = t.clamp(pos) - t.min;
        // A physical mouse coordinate can be a repeating fraction in
        // egui points. Snap back to the capture grid before export planning.
        Some(Point::new(
            (doc.min.x + f64::from(p.x) / f64::from(t.width()) * doc.width()).round(),
            (doc.min.y + f64::from(p.y) / f64::from(t.height()) * doc.height()).round(),
        ))
    }
    fn execute(&mut self, cmd: EditorCommand) -> Result<bool> {
        use EditorCommand::*;
        use cookie_cutter_core::ZOrderDirection as Z;
        let mut save = None;
        let effect = match cmd {
            CanvasPointerPress {
                x,
                y,
                time,
                button,
                shift,
                control,
                alt,
                ..
            } => {
                self.controller.set_modifiers(InteractionModifiers {
                    shift,
                    control,
                    alt,
                });
                let Some(p) = self.point(x, y, false) else {
                    return Ok(false);
                };
                self.press = Some(p);
                let double = self.last_click.take().is_some_and(|(at, pt)| {
                    time.wrapping_sub(at) < 400 && (pt.x - p.x).hypot(pt.y - p.y) < 4.
                });
                match button {
                    3 => self.controller.route_pointer_resize_press(p)?,
                    1 if double && !(shift || control || alt) => {
                        self.controller.route_pointer_double_click(p, None)?
                    }
                    1 => self.controller.route_pointer_press(p, None)?,
                    _ => ControllerAction::None,
                }
            }
            CanvasPointerMotion {
                x,
                y,
                shift,
                control,
                alt,
                ..
            } => {
                let Some(p) = self.point(x, y, true) else {
                    return Ok(false);
                };
                self.controller.set_modifiers(InteractionModifiers {
                    shift,
                    control,
                    alt,
                });
                if self
                    .press
                    .is_some_and(|pt| (pt.x - p.x).hypot(pt.y - p.y) > 4.)
                {
                    self.press = None;
                }
                self.controller.route_pointer_motion(p, None)?
            }
            CanvasPointerRelease {
                x,
                y,
                button,
                time,
                shift,
                control,
                alt,
                ..
            } if matches!(button, 1 | 3) => {
                let Some(p) = self.point(x, y, true) else {
                    return Ok(false);
                };
                self.controller.set_modifiers(InteractionModifiers {
                    shift,
                    control,
                    alt,
                });
                if button == 1
                    && self
                        .press
                        .take()
                        .is_some_and(|pt| (pt.x - p.x).hypot(pt.y - p.y) < 4.)
                {
                    self.last_click = Some((time, p))
                }
                self.controller.route_pointer_release(p, None)?
            }
            CanvasPointerLeave => self.controller.pointer_leave(),
            InvokeShortcut { action } => actions::dispatch(&mut self.controller, action)?,
            ActivateTool { tool } => self
                .controller
                .activate_toolbar(toolbar::ToolbarItem::Tool(tool))?,
            RestoreTool { tool } => self.controller.restore_tool(tool)?,
            Reorder { direction } => self.controller.reorder_selected_objects(match direction {
                EditorDirection::Backward => Z::Backward,
                EditorDirection::Forward => Z::Forward,
                EditorDirection::Front => Z::Front,
                EditorDirection::Back => Z::Back,
            })?,
            Finalize { action, save_path } => {
                save = save_path;
                self.controller.finalize(action)?
            }
            SetExportPadding { pixels } => {
                self.padding.update(pixels, self.context.input(|i| i.time));
                ControllerAction::Redraw
            }
            SelectProfile {
                index,
                tool_defaults,
            } => {
                self.toolbar.apply_profile(index, &tool_defaults);
                self.controller.select_profile(index, *tool_defaults)?
            }
            UpdateToolDefaults { tool_defaults } => {
                self.controller.update_tool_defaults(*tool_defaults)?;
                ControllerAction::ToolbarRedraw
            }
            UpdateSelectedObjectDefaults {
                object_id,
                tool_defaults,
            } => self
                .controller
                .update_selected_object_defaults(object_id, *tool_defaults)?,
            TextEdited {
                text, cursor_byte, ..
            } => self
                .controller
                .replace_active_text_from_ui(&text, cursor_byte)?,
            TextCursorMoved { cursor_byte, .. } => {
                self.controller.move_active_text_caret_from_ui(cursor_byte)
            }
            Closed => ControllerAction::Cancel,
            _ => ControllerAction::None,
        };
        match effect {
            ControllerAction::Finalize(action) => {
                let doc = self.controller.finalization_document()?;
                delivery::deliver(
                    action,
                    save,
                    &doc,
                    std::slice::from_ref(self.capture.as_ref()),
                    &self.config,
                    self.toolbar.export_padding_pixels,
                )?;
                self.completed.set(true);
                self.context.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ControllerAction::Cancel => {
                self.context.send_viewport_cmd(egui::ViewportCommand::Close)
            }
            ControllerAction::Instruction => {
                self.notice = Some("Select a capture region first".into())
            }
            ControllerAction::None => return Ok(false),
            _ => self.notice = None,
        }
        Ok(true)
    }
    fn refresh(&mut self) -> Result<()> {
        let doc = self.controller.presentation_document();
        if self.scene.objects != doc.scene_objects {
            if self.preview.is_none() {
                self.preview = Some(Preview::new(self.capture.clone(), &self.config.limits)?);
            }
            let preview = self.preview.as_mut().expect("created above");
            let damage = preview.damage(&self.scene.objects, &doc)?;
            if let Some(texture) = &mut self.texture {
                texture.update(preview, &doc, damage)?;
            } else {
                let dest = self.software.get_or_insert_with(|| {
                    let mut image = self.capture.image.clone();
                    flatten(&mut image, [24, 24, 28]);
                    image
                });
                for area in damage {
                    let mut patch = preview.render(&doc, area)?;
                    flatten(&mut patch, [24, 24, 28]);
                    area.blit(&patch, dest)?;
                }
            }
        }
        self.scene = self
            .controller
            .presentation_metadata(self.config.capture.dim_amount, self.notice.clone())
            .into_state(doc.scene_objects);
        self.toolbar.tool = self.controller.active_tool();
        if let Some((text, caret)) = self.controller.active_text_editor_state() {
            self.toolbar.text_control(true, &text, caret);
        } else {
            self.toolbar.text_control(false, "", 0);
        }
        Ok(())
    }

    fn paint_image(&self, painter: &egui::Painter, id: egui::TextureId) {
        let target = self.target;
        painter.image(
            id,
            target,
            Rect::from_min_max(Pos2::ZERO, egui::pos2(1., 1.)),
            Color32::WHITE,
        );
        let dim = (self.scene.dim_amount.clamp(0., 1.) * 255.).round() as u8;
        if dim == 0 {
            return;
        }
        let doc = self.capture.snapshot.logical_rect;
        let revealed = if self.scene.padded_regions.is_empty() {
            &self.scene.undimmed_regions
        } else {
            &self.scene.padded_regions
        };
        let holes: Vec<_> = revealed
            .iter()
            .map(|r| content::mapped_rect(*r, doc, target))
            .collect();
        let mut mask = egui::Mesh::default();
        for rect in padding::geometry(&[target], &holes).0 {
            mask.add_colored_rect(rect, Color32::from_black_alpha(dim));
        }
        if !mask.is_empty() {
            painter.add(mask);
        }
    }
}

impl host::Ui for Canvas {
    fn input(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        use cookie_cutter_core::shortcuts::ShortcutAction;
        let text = ctx.wants_keyboard_input();
        self.toolbar.route_panel_drag(ctx, &mut input.events);
        input.events.retain(|event| {
            let (key, modifiers, repeat) = match event {
                egui::Event::Key {
                    key,
                    pressed: false,
                    ..
                } => {
                    if self.temporary_select.is_some_and(|(k, _, _)| k == *key)
                        && let Some((_, tool, time)) = self.temporary_select.take()
                        && time.elapsed() >= Duration::from_millis(250)
                    {
                        self.toolbar.restore_tool(tool, &mut self.hotkeys);
                    }
                    return true;
                }
                egui::Event::Key {
                    key,
                    modifiers,
                    repeat,
                    ..
                } => (*key, *modifiers, *repeat),
                egui::Event::Copy => (egui::Key::C, egui::Modifiers::CTRL, false),
                egui::Event::Cut => (egui::Key::X, egui::Modifiers::CTRL, false),
                egui::Event::Paste(_) => (egui::Key::V, egui::Modifiers::CTRL, false),
                _ => return true,
            };
            let Some(action) =
                host::keysym(key).and_then(|k| self.toolbar.resolve_shortcut(k, modifiers, text))
            else {
                return true;
            };
            if repeat && !shortcuts::repeats(action) {
                return false;
            }
            if action == ShortcutAction::Select && self.temporary_select.is_none() {
                self.temporary_select = Some((key, self.toolbar.tool, Instant::now()));
            }
            self.toolbar.invoke_shortcut(action, &mut self.hotkeys);
            false
        });
        self.events = input.events.clone();
    }
    fn image_side(&self) -> u32 {
        self.source.width.max(self.source.height)
    }
    fn draw(&mut self, ctx: &egui::Context, gpu: Option<&mut gpu::Gpu>) -> Result<()> {
        self.outgoing.clear();
        // Don't change the press target under a gesture. A release schedules
        // a fresh hover even if the cursor stays still.
        if self
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerButton { .. }))
        {
            ctx.request_repaint();
        } else if !self.canvas_buttons.iter().any(|pressed| *pressed)
            && self.targets.update(&self.monitors)
        {
            self.controller
                .set_region_targets(self.targets.current().to_vec());
        }
        test_geometry::begin_pass(ctx);
        let screen = ctx.viewport_rect();
        let doc = self.capture.snapshot.logical_rect;
        // Only file imports are fitted. A screen capture is a physical
        // desktop snapshot, even when its monitors have different DPIs.
        self.target = if self.imported {
            let size = Vec2::new(doc.width() as f32, doc.height() as f32) / ctx.pixels_per_point();
            let ratio = (screen.width() / size.x)
                .min(screen.height() / size.y)
                .min(1.);
            Rect::from_center_size(screen.center(), size * ratio)
        } else {
            screen
        };
        let target = self.target;
        let now = ctx.input(|i| i.time);
        let painter = ctx.layer_painter(egui::LayerId::background());
        self.scene.padded_regions = self.padding.regions(&self.scene, &self.monitors, now);
        if let Some(gpu) = gpu {
            if self.texture.is_none() {
                self.texture = gpu.desktop(&self.capture);
            }
            if let Some(texture) = &self.texture {
                self.paint_image(&painter, texture.id);
            }
        } else if self.texture.take().is_some() && !self.scene.objects.is_empty() {
            // Device loss discards GPU resources. Rebuild once from the source
            // and the current scene, never from a stale or unfiltered frame.
            let doc = self.controller.presentation_document();
            let preview = self.preview.as_mut().expect("edited desktop");
            let mut image = preview.render(&doc, preview.full())?;
            flatten(&mut image, [24, 24, 28]);
            self.software = Some(image);
        } else if self.software.is_none() && !self.capture.image.known_opaque() {
            let mut image = self.capture.image.clone();
            flatten(&mut image, [24, 24, 28]);
            self.software = Some(image);
        }
        let preview = content::Preview {
            scene: &self.scene,
            padded_regions: &self.scene.padded_regions,
        };
        content::chrome(
            &painter,
            &self.config.editor,
            preview,
            &[],
            doc,
            target,
            now as f32,
        );
        if self.monitors.len() > 1 {
            self.toolbar.toolbar_screen = Some(content::mapped_rect(self.active, doc, target));
        }
        self.toolbar
            .show(ctx, &self.name, &self.scene, &mut self.outgoing);
        self.toolbar.qr.borrow_mut().canvas(
            ctx,
            doc,
            target,
            &self.toolbar.qr_defaults,
            &self.config.editor.shortcuts,
        );
        let active = !self.toolbar.has_dialog() && !self.toolbar.qr.borrow().active;
        if active
            && !rotation_cursor::paint(
                ctx,
                self.toolbar.tool,
                &self.config.editor,
                &self.scene,
                doc,
                target,
                false,
            )
        {
            brush_cursor::paint(
                ctx,
                self.toolbar.tool,
                &self.toolbar.defaults,
                target,
                f64::from(target.width()) / doc.width(),
                false,
            );
        }
        let hover = active
            .then(|| {
                region_hover::target(
                    ctx,
                    self.toolbar.tool,
                    self.targets.current(),
                    &self.scene.regions,
                    &self.scene.selected_regions,
                    doc,
                    target,
                    false,
                )
            })
            .flatten();
        self.hover.update(hover, now);
        if let Some(bounds) = self.hover.sample(now) {
            region_hover::paint_bounds(
                ctx,
                &self.config.editor.target_highlight_color,
                bounds,
                doc,
                target,
            );
        }
        if self.hover.moving(now)
            || self.padding.moving(now)
            || !self.scene.selected_objects.is_empty()
            || !self.scene.selected_regions.is_empty()
        {
            ctx.request_repaint_after(Duration::from_millis(32));
        }
        if let Some(msg) = &self.notice {
            egui::Area::new("notice".into())
                .anchor(egui::Align2::CENTER_BOTTOM, Vec2::new(0., -24.))
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(msg));
                });
        }
        Ok(())
    }
    fn commit(&mut self, ctx: &egui::Context) -> Result<()> {
        test_geometry::report(ctx, &self.name);
        self.outgoing.append(&mut self.hotkeys);
        self.toolbar.poll_dialog(&mut self.outgoing);
        let modifiers = ctx.input(|i| i.modifiers);
        let events = std::mem::take(&mut self.events);
        let scene = std::mem::replace(
            &mut self.scene,
            self.controller
                .presentation_metadata(0., None)
                .into_state(vec![]),
        );
        self.route_canvas_events(
            &events,
            modifiers,
            self.started.elapsed().as_millis() as u32,
            &scene,
        )?;
        self.scene = scene;
        let mut redraw = false;
        for mut cmd in std::mem::take(&mut self.outgoing) {
            self.toolbar.validate_tool_command(&mut cmd);
            match self.execute(cmd) {
                Ok(changed) => redraw |= changed,
                Err(error) => {
                    self.notice = Some(error.to_string());
                    redraw = true;
                }
            }
            if self.completed.get() {
                break;
            }
        }
        if self.completed.get() {
            ctx.request_repaint();
            return Ok(());
        }
        if redraw {
            self.refresh()?;
            ctx.request_repaint();
        }
        let mut qr = self.toolbar.qr.borrow_mut();
        if qr.service(
            || {
                qr::Frame::snapshot(
                    &self.source,
                    self.capture.snapshot.logical_rect,
                    &self.lease,
                )
                .map(|frame| vec![frame])
                .map_err(|e| e.to_string())
            },
            self.budget.clone(),
        ) {
            self.completed.set(true);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if qr.pending() || self.toolbar.has_dialog() {
            ctx.request_repaint_after(Duration::from_millis(20))
        }
        Ok(())
    }
    fn presented(&mut self) -> Result<()> {
        if self.config.capture.easy_window_section_selection {
            self.targets.start(
                &self.context,
                &self.capture,
                &self.monitors,
                &self.budget,
                &self.lease,
                &self.config.limits,
            );
        }
        let mut out = std::io::stdout().lock();
        out.write_all(b"READY\n")?;
        out.flush()?;
        Ok(())
    }
    fn display_changed(&self) -> bool {
        self.desktop != capture::desktop()
    }
    fn background(&mut self, buf: &mut [u32], [w, h]: [usize; 2]) {
        let img = self.software.as_ref().unwrap_or(&self.capture.image);
        let (iw, ih) = (img.width() as usize, img.height() as usize);
        let ppp = self.context.pixels_per_point();
        let dest = self.target;
        let (x0, y0, tw, th) = if self.imported {
            let x = (dest.left() * ppp).round().max(0.) as usize;
            let y = (dest.top() * ppp).round().max(0.) as usize;
            (
                x,
                y,
                ((dest.width() * ppp).round() as usize).min(w.saturating_sub(x)),
                ((dest.height() * ppp).round() as usize).min(h.saturating_sub(y)),
            )
        } else {
            (0, 0, w, h)
        };
        let doc = self.capture.snapshot.logical_rect;
        let revealed = if self.scene.padded_regions.is_empty() {
            &self.scene.undimmed_regions
        } else {
            &self.scene.padded_regions
        };
        let dim = ((1. - self.scene.dim_amount.clamp(0., 1.)) * 255.).round() as u32;
        let mask: Vec<_> = revealed
            .iter()
            .map(|r| content::mapped_rect(*r, doc, dest))
            .collect();
        if tw != w || th != h {
            buf.fill(0x18181c);
        }
        if tw == 0 || th == 0 {
            return;
        }
        let mut spans = Vec::with_capacity(mask.len());
        for j in 0..th {
            let row = &mut buf[(y0 + j) * w + x0..][..tw];
            let sy = j * ih / th;
            let pixels = &img.as_rgba().as_chunks::<4>().0[sy * iw..][..iw];
            // The backing image is already opaque. Transfer native captures
            // row-by-row without resampling or compositing unchanged pixels.
            if iw == tw {
                for (color, pixel) in row.iter_mut().zip(pixels) {
                    *color = u32::from_be_bytes(*pixel) >> 8;
                }
            } else {
                for (i, color) in row.iter_mut().enumerate() {
                    *color = u32::from_be_bytes(pixels[i * iw / tw]) >> 8;
                }
            }
            if dim == 255 {
                continue;
            }
            let y = (y0 + j) as f32 / ppp;
            spans.clear();
            spans.extend(
                mask.iter()
                    .filter(|r| r.top() <= y && y < r.bottom())
                    .map(|r| {
                        let x = |v: f32| ((v * ppp).round() as usize).saturating_sub(x0).min(tw);
                        (x(r.left()), x(r.right()))
                    }),
            );
            spans.sort_unstable();
            let mut end = 0;
            for (left, right) in spans.iter().copied().chain([(tw, tw)]) {
                if left > end {
                    for p in &mut row[end..left] {
                        *p = ((((*p & 0xff00ff) * dim) >> 8) & 0xff00ff)
                            | ((((*p & 0xff00) * dim) >> 8) & 0xff00);
                    }
                }
                end = end.max(right);
            }
        }
    }
}

pub(super) fn run() -> Result<bool> {
    capture::init_dpi()?;
    let imported = match std::env::args_os().nth(1) {
        None => false,
        Some(v) if v == "--stdin" => true,
        _ => return Err("Unexpected editor argument".into()),
    };
    let ctx = ui_fonts::context();
    let completed = Rc::new(Cell::new(false));
    let canvas = Canvas::new(&ctx, load_config()?, imported, completed.clone())?;
    let bounds = canvas.viewport;
    host::run("Cookie Cutter", ctx, canvas, Some(bounds))?;
    Ok(completed.get())
}
