//! Toolbar widgets and canvas-only event routing.
use crate::*;
use cookie_cutter_core::{
    TextWeight, ToolKind,
    config::{ArrowHead, HexColor, QrToolConfig, ShapeKind, StrokeCap, ToolDefaults},
    scene::{CapStyle, Rgba, SceneObjectPayload},
    shortcuts::ShortcutAction,
};

fn separate_region_action(
    title: &str,
) -> Option<(&'static str, cookie_cutter_editor_protocol::EditorAction)> {
    use cookie_cutter_editor_protocol::EditorAction;
    match title {
        "Save" => Some(("Save regions separately", EditorAction::SaveRegions)),
        "Pin" => Some(("Pin regions separately", EditorAction::PinRegions)),
        "Send to Pantry" => Some((
            "Send regions separately to Pantry",
            EditorAction::SendRegionsToPantry,
        )),
        _ => None,
    }
}

const EXPORT_PADDING_VALUES: [u32; 8] = [0, 4, 8, 16, 32, 48, 64, 128];

pub struct Toolbar {
    pub tool: ToolKind,
    pub qr: Rc<RefCell<crate::qr::State>>,
    pub defaults: ToolDefaults,
    pub tool_config: cookie_cutter_core::config::EditorConfig,
    pantry_enabled: bool,
    rolling_pin_enabled: bool,
    pub profile: u8,
    pub export_padding_pixels: u32,
    pub(super) qr_defaults: QrToolConfig,
    profiles: Vec<ToolDefaults>,
    save_as: bool,
    save_dialog: Option<crate::save_dialog::SaveDialog>,
    text_active: bool,
    text: String,
    cursor_byte: usize,
    focus_text: bool,
    /// A spanning desktop window anchors its toolbar to one monitor.
    pub(super) toolbar_screen: Option<Rect>,
    panel_position: Option<Pos2>,
    grip_rect: Rect,
    panel_drag: Option<(egui::PointerButton, Vec2)>,
    dialog_error: Option<String>,
}

impl Toolbar {
    #[cfg(test)]
    pub fn new(bootstrap: &EditorBootstrap) -> Self {
        Self::with_qr(bootstrap, Rc::default())
    }
    pub fn with_qr(bootstrap: &EditorBootstrap, qr: Rc<RefCell<crate::qr::State>>) -> Self {
        qr.borrow_mut().pantry_config = bootstrap.pantry.clone();
        let default_qr =
            bootstrap.editor.default_tool == cookie_cutter_core::config::DefaultTool::Qr;
        let qr_enabled = !bootstrap
            .editor
            .disabled_tools
            .contains(&cookie_cutter_core::config::DisabledTool::Qr);
        if default_qr && qr_enabled && !qr.borrow().active {
            qr.borrow_mut().activate();
        }
        let mut tool_config = bootstrap.editor.clone();
        tool_config.shortcuts = tool_config
            .shortcuts
            .with_pin_enabled(bootstrap.rolling_pin.enable);
        Self {
            tool: if default_qr {
                if qr_enabled {
                    ToolKind::Pointer
                } else {
                    ToolKind::Region
                }
            } else if bootstrap.editor.tool_enabled(
                bootstrap.active_tool,
                bootstrap.tool_defaults.rectangle.shape,
            ) {
                bootstrap.active_tool
            } else {
                ToolKind::Region
            },
            tool_config,
            pantry_enabled: bootstrap.pantry.enable,
            rolling_pin_enabled: bootstrap.rolling_pin.enable,
            qr,
            defaults: bootstrap.tool_defaults.clone(),
            profile: 0,
            export_padding_pixels: 0,
            qr_defaults: bootstrap.tool_defaults.qr.clone(),
            profiles: std::iter::once(bootstrap.tool_defaults.clone())
                .chain(bootstrap.profiles.clone())
                .collect(),
            save_as: bootstrap.save_as,
            save_dialog: None,
            text_active: false,
            text: String::new(),
            cursor_byte: 0,
            focus_text: false,
            toolbar_screen: None,
            panel_position: None,
            grip_rect: Rect::NOTHING,
            panel_drag: None,
            dialog_error: None,
        }
    }
    pub fn activate_qr(&mut self, commands: &mut Vec<EditorCommand>) {
        if self
            .tool_config
            .disabled_tools
            .contains(&cookie_cutter_core::config::DisabledTool::Qr)
        {
            return;
        }
        self.qr.borrow_mut().activate();
        // Finish text editing/gestures through the existing neutral tool. QR
        // pointer routing remains local and cannot mutate document geometry.
        self.tool = ToolKind::Pointer;
        commands.push(EditorCommand::ActivateTool {
            tool: ToolKind::Pointer,
        });
    }
    pub fn request_profile(&mut self, index: u8, commands: &mut Vec<EditorCommand>) {
        if self.qr.borrow().active {
            return;
        }
        let current = commands
            .iter()
            .rev()
            .find_map(|command| match command {
                EditorCommand::SelectProfile { index, .. } => Some(*index),
                _ => None,
            })
            .unwrap_or(self.profile);
        if index == current || index > 9 {
            return;
        }
        self.profiles[usize::from(self.profile)] = self.defaults.clone();
        if let Some(defaults) = self.profiles.get(usize::from(index)) {
            commands.push(EditorCommand::SelectProfile {
                index,
                tool_defaults: Box::new(defaults.clone()),
            });
        }
    }
    pub fn apply_profile(&mut self, index: u8, defaults: &ToolDefaults) {
        self.profiles[usize::from(self.profile)] = self.defaults.clone();
        self.profile = index;
        self.defaults = defaults.clone();
        self.defaults.qr = self.qr_defaults.clone();
        if !self.tool_enabled(self.tool) {
            self.tool = ToolKind::Region;
        }
    }
    pub fn tool_enabled(&self, tool: ToolKind) -> bool {
        self.tool_config
            .tool_enabled(tool, self.defaults.rectangle.shape)
    }
    pub fn validate_tool_command(&self, command: &mut EditorCommand) {
        if let EditorCommand::ActivateTool { tool } | EditorCommand::RestoreTool { tool } = command
            && !self.tool_enabled(*tool)
        {
            *tool = ToolKind::Region;
        }
    }
    pub fn restore_tool(&mut self, tool: ToolKind, commands: &mut Vec<EditorCommand>) {
        let mut command = EditorCommand::RestoreTool { tool };
        self.validate_tool_command(&mut command);
        if let EditorCommand::RestoreTool { tool } = command {
            self.tool = tool;
        }
        commands.push(command);
    }
    pub fn has_dialog(&self) -> bool {
        self.save_dialog.is_some()
    }
    pub fn open_save_as(&mut self) {
        if self.save_dialog.is_none() {
            self.dialog_error = None;
            self.save_dialog = Some(crate::save_dialog::SaveDialog::new());
        }
    }
    pub fn resolve_shortcut(
        &self,
        keysym: u32,
        modifiers: egui::Modifiers,
        text_focus: bool,
    ) -> Option<ShortcutAction> {
        crate::shortcuts::resolve(
            &self.tool_config.shortcuts,
            keysym,
            modifiers,
            text_focus || self.text_active,
            self.qr.borrow().active,
        )
    }
    pub fn invoke_shortcut(&mut self, action: ShortcutAction, commands: &mut Vec<EditorCommand>) {
        if self.has_dialog() || (action == ShortcutAction::Pin && !self.rolling_pin_enabled) {
            return;
        }
        if let Some(tool) = crate::shortcuts::tool(action) {
            self.activate_shortcut(tool, commands);
            return;
        }
        if let Some(index) = crate::shortcuts::profile(action) {
            self.request_profile(index, commands);
            return;
        }
        if action == ShortcutAction::SaveAs || (action == ShortcutAction::Save && self.save_as) {
            self.open_save_as();
            return;
        }
        match action {
            ShortcutAction::Qr => self.activate_qr(commands),
            ShortcutAction::QrPrevious | ShortcutAction::QrNext => {
                self.qr
                    .borrow_mut()
                    .navigate(action == ShortcutAction::QrNext);
            }
            ShortcutAction::QrExit => self.qr.borrow_mut().deactivate(),
            ShortcutAction::Copy | ShortcutAction::Save | ShortcutAction::Pin => {
                let action = match action {
                    ShortcutAction::Copy => cookie_cutter_editor_protocol::EditorAction::Copy,
                    ShortcutAction::Save => cookie_cutter_editor_protocol::EditorAction::Save,
                    ShortcutAction::Pin => cookie_cutter_editor_protocol::EditorAction::Pin,
                    _ => unreachable!(),
                };
                commands.push(EditorCommand::Finalize {
                    action,
                    save_path: None,
                });
            }
            ShortcutAction::Close => commands.push(EditorCommand::Closed),
            _ => commands.push(EditorCommand::InvokeShortcut { action }),
        }
    }
    fn compact_controls(
        &mut self,
        ui: &mut egui::Ui,
        tool: ToolKind,
        values: &mut ToolDefaults,
        selected: bool,
        commands: &mut Vec<EditorCommand>,
    ) {
        if !self.qr.borrow().active {
            let name = if self.profile == 0 {
                "Default".to_string()
            } else {
                format!("Profile {}", self.profile)
            };
            let arrow = egui::Id::new("profile-chevron");
            let tile =
                egui::Button::new((name.as_str(), egui::Atom::custom(arrow, Vec2::splat(12.))))
                    .atom_ui(ui);
            if let Some(rect) = tile.rect(arrow) {
                crate::icons::paint(ui.painter(), rect, "Menu arrow", ui.visuals().text_color());
            }
            let button = tile.response.on_hover_text("Tool settings and profile");
            crate::test_geometry::record(ui.ctx(), "Tool settings", button.rect);
            egui::Popup::menu(&button)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_width((ui.ctx().content_rect().width() - 40.).clamp(160., 350.));
                    ui.spacing_mut().item_spacing = Vec2::new(6., 8.);
                    ui.horizontal(|ui| {
                        ui.label("Profile")
                            .on_hover_text(crate::shortcuts::profile_hint(
                                &self.tool_config.shortcuts,
                            ));
                        egui::ComboBox::from_id_salt("compact-profile")
                            .selected_text(name)
                            .icon(crate::icons::combo_icon)
                            .show_ui(ui, |ui| {
                                for index in 0..=9 {
                                    let text = if index == 0 {
                                        "Default".to_owned()
                                    } else {
                                        format!("Profile {index}")
                                    };
                                    if ui.selectable_label(index == self.profile, text).clicked() {
                                        self.request_profile(index, commands);
                                    }
                                }
                            });
                    });
                    if !matches!(tool, ToolKind::Region | ToolKind::Pointer) {
                        ui.separator();
                        ui.horizontal_wrapped(|ui| parameters(ui, tool, values));
                    }
                });
        }
        let response = egui::ComboBox::from_id_salt("compact-padding")
            .selected_text(format!("{} px", self.export_padding_pixels))
            .icon(crate::icons::combo_icon)
            .width(72.)
            .show_ui(ui, |ui| {
                ui.label("Output padding");
                for pixels in EXPORT_PADDING_VALUES {
                    let item = ui.selectable_label(
                        self.export_padding_pixels == pixels,
                        format!("{pixels} px"),
                    );
                    crate::test_geometry::record(ui.ctx(), &format!("Padding {pixels}"), item.rect);
                    if item.clicked() && self.export_padding_pixels != pixels {
                        self.export_padding_pixels = pixels;
                        commands.push(EditorCommand::SetExportPadding { pixels });
                    }
                }
            })
            .response
            .on_hover_text("Output padding");
        crate::test_geometry::record(ui.ctx(), "Padding", response.rect);
        for (title, action) in [
            ("Undo", ShortcutAction::Undo),
            ("Redo", ShortcutAction::Redo),
        ] {
            if crate::ribbon::icon_tile(ui, title, false, false)
                .on_hover_text(crate::shortcuts::hint(
                    &self.tool_config.shortcuts,
                    action,
                    title,
                ))
                .clicked()
            {
                commands.push(EditorCommand::InvokeShortcut { action });
            }
        }
        if selected {
            arrange(ui, commands);
        }
    }
    fn padding_control(&mut self, ui: &mut egui::Ui, commands: &mut Vec<EditorCommand>) {
        let values = EXPORT_PADDING_VALUES;
        let label = ui.label("Output padding");
        ui.add_space(4.);
        let mut index = values
            .iter()
            .position(|&pixels| pixels == self.export_padding_pixels)
            .unwrap_or(0);
        let width = (ui.available_width() - ui.spacing().item_spacing.x).clamp(140., 244.);
        let slider = ui.allocate_ui_with_layout(
            Vec2::new(width, 36.),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                let response = ui
                    .scope(|ui| {
                        ui.spacing_mut().slider_width = width;
                        ui.spacing_mut().interact_size.y = 20.;
                        // Keep egui's drag, keyboard and focus handling; paint the
                        // discrete track and handle together with their labels.
                        let widgets = &mut ui.visuals_mut().widgets;
                        for visuals in [
                            &mut widgets.inactive,
                            &mut widgets.hovered,
                            &mut widgets.active,
                        ] {
                            visuals.bg_fill = Color32::TRANSPARENT;
                            visuals.fg_stroke = egui::Stroke::NONE;
                        }
                        ui.add(
                            egui::Slider::new(&mut index, 0..=values.len() - 1)
                                .show_value(false)
                                .smart_aim(false)
                                .trailing_fill(false)
                                .handle_shape(egui::style::HandleShape::Circle),
                        )
                    })
                    .inner
                    .labelled_by(label.id);
                let radius = response.rect.height() / 2.5;
                let track = response.rect.x_range().shrink(radius);
                let y = response.rect.center().y;
                let (labels, _) =
                    ui.allocate_exact_size(Vec2::new(width, 16.), egui::Sense::hover());
                ui.painter().line_segment(
                    [Pos2::new(track.min, y), Pos2::new(track.max, y)],
                    egui::Stroke::new(2.0_f32, Color32::from_gray(120)),
                );
                for (stop, pixels) in values.iter().enumerate() {
                    let x = egui::lerp(track, stop as f32 / (values.len() - 1) as f32);
                    ui.painter()
                        .circle_filled(Pos2::new(x, y), 3., Color32::from_gray(158));
                    ui.painter().text(
                        Pos2::new(x, labels.center().y),
                        egui::Align2::CENTER_CENTER,
                        pixels.to_string(),
                        egui::FontId::proportional(12.),
                        if stop == index {
                            crate::ribbon::ACCENT
                        } else {
                            ui.visuals().text_color()
                        },
                    );
                }
                ui.painter().circle(
                    Pos2::new(
                        egui::lerp(track, index as f32 / (values.len() - 1) as f32),
                        y,
                    ),
                    3.5,
                    Color32::from_rgb(28, 158, 184),
                    egui::Stroke::new(
                        1.0_f32,
                        if response.has_focus() {
                            Color32::WHITE
                        } else {
                            crate::ribbon::ACCENT
                        },
                    ),
                );
                response.on_hover_text(format!("{} pixels", values[index]))
            },
        );
        let response = slider.inner;
        crate::test_geometry::record(ui.ctx(), "Padding", response.rect);
        crate::test_geometry::record(
            ui.ctx(),
            "Padding control",
            label.rect.union(slider.response.rect),
        );
        if response.changed() {
            self.export_padding_pixels = values[index];
            commands.push(EditorCommand::SetExportPadding {
                pixels: self.export_padding_pixels,
            });
        }
    }
    fn scroll_padding(
        &mut self,
        ctx: &egui::Context,
        unit: egui::MouseWheelUnit,
        delta: f32,
    ) -> Option<EditorCommand> {
        let steps =
            crate::tool_parameters::wheel_steps(ctx, egui::Id::new("padding-wheel"), unit, delta);
        if steps == 0. {
            return None;
        }
        let index = EXPORT_PADDING_VALUES
            .iter()
            .position(|&pixels| pixels == self.export_padding_pixels)
            .unwrap_or(0);
        let next =
            (index as f64 + steps).clamp(0., (EXPORT_PADDING_VALUES.len() - 1) as f64) as usize;
        let pixels = EXPORT_PADDING_VALUES[next];
        if pixels == self.export_padding_pixels {
            return None;
        }
        self.export_padding_pixels = pixels;
        Some(EditorCommand::SetExportPadding { pixels })
    }
    pub fn poll_dialog(&mut self, commands: &mut Vec<EditorCommand>) -> bool {
        let Some(dialog) = &mut self.save_dialog else {
            return false;
        };
        let Some(result) = dialog.poll() else {
            return false;
        };
        match result {
            Ok(Some(path)) => commands.push(EditorCommand::Finalize {
                action: cookie_cutter_editor_protocol::EditorAction::Save,
                save_path: Some(path),
            }),
            Ok(None) => {}
            Err(error) => self.dialog_error = Some(format!("Could not open Save As: {error}")),
        }
        self.save_dialog = None;
        true
    }
    pub fn cancel_dialog(&mut self) -> bool {
        self.save_dialog.take().is_some()
    }
    pub fn text_control(&mut self, active: bool, text: &str, cursor: usize) {
        self.focus_text =
            active && (!self.text_active || self.text != text || self.cursor_byte != cursor);
        self.text_active = active;
        self.text = text.into();
        self.cursor_byte = cursor;
    }
    fn compact(&self) -> bool {
        self.tool_config.toolbar_layout == cookie_cutter_core::config::ToolbarLayout::Compact
    }
    fn tool_button(
        &mut self,
        ui: &mut egui::Ui,
        tool: ToolKind,
        title: &str,
        commands: &mut Vec<EditorCommand>,
    ) {
        if !self.tool_enabled(tool) {
            return;
        }
        if crate::ribbon::tool(
            ui,
            title,
            self.tool == tool && !self.qr.borrow().active,
            false,
            self.compact(),
        )
        .on_hover_text(crate::shortcuts::tool_hint(
            &self.tool_config.shortcuts,
            tool,
            title,
        ))
        .clicked()
        {
            self.qr.borrow_mut().deactivate();
            self.tool = tool;
            commands.push(EditorCommand::ActivateTool { tool });
        }
    }
    fn tool_menu(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        tools: &[(ToolKind, &str)],
        commands: &mut Vec<EditorCommand>,
    ) {
        let tools: Vec<_> = tools
            .iter()
            .copied()
            .filter(|(tool, _)| self.tool_enabled(*tool))
            .collect();
        match tools.as_slice() {
            [] => return,
            [(tool, title)] => {
                self.tool_button(ui, *tool, title, commands);
                return;
            }
            _ => {}
        }
        let active = tools
            .iter()
            .find(|(tool, _)| self.tool == *tool && !self.qr.borrow().active);
        let label = active.map_or(title, |(_, label)| *label);
        let mut response = crate::ribbon::tool(ui, label, active.is_some(), true, self.compact());
        if self.compact() && active.is_none() {
            response = response.on_hover_text(title);
        }
        if let Some((tool, _)) = active {
            response = response.on_hover_text(crate::shortcuts::tool_hint(
                &self.tool_config.shortcuts,
                *tool,
                label,
            ));
        }
        egui::Popup::menu(&response).show(|ui| {
            for &(tool, title) in &tools {
                if crate::icons::button(ui, title, Some(self.tool == tool))
                    .on_hover_text(crate::shortcuts::tool_hint(
                        &self.tool_config.shortcuts,
                        tool,
                        title,
                    ))
                    .clicked()
                {
                    self.qr.borrow_mut().deactivate();
                    self.tool = tool;
                    commands.push(EditorCommand::ActivateTool { tool });
                    ui.close();
                }
            }
        });
    }
    pub fn activate_shortcut(
        &mut self,
        shortcut: crate::shortcuts::ToolShortcut,
        commands: &mut Vec<EditorCommand>,
    ) {
        let enabled = match shortcut {
            crate::shortcuts::ToolShortcut::Tool(tool) => self.tool_enabled(tool),
            crate::shortcuts::ToolShortcut::Shape(shape) => self.tool_config.shape_enabled(shape),
        };
        if !enabled {
            return;
        }
        self.qr.borrow_mut().deactivate();
        self.tool = match shortcut {
            crate::shortcuts::ToolShortcut::Tool(tool) => tool,
            crate::shortcuts::ToolShortcut::Shape(shape) => {
                if self.defaults.rectangle.shape != shape {
                    self.defaults.rectangle.shape = shape;
                    commands.push(EditorCommand::UpdateToolDefaults {
                        tool_defaults: Box::new(self.defaults.clone()),
                    });
                }
                ToolKind::Rectangle
            }
        };
        commands.push(EditorCommand::ActivateTool { tool: self.tool });
    }
    fn shape_menu(&mut self, ui: &mut egui::Ui, commands: &mut Vec<EditorCommand>) {
        let shapes: Vec<_> = ShapeKind::ALL
            .into_iter()
            .filter(|shape| self.tool_config.shape_enabled(*shape))
            .collect();
        let ellipse = self.tool_enabled(ToolKind::Ellipse);
        if shapes.len() + usize::from(ellipse) <= 1 {
            if let Some(&shape) = shapes.first() {
                if crate::ribbon::tool(
                    ui,
                    shape.label(),
                    self.tool == ToolKind::Rectangle && !self.qr.borrow().active,
                    false,
                    self.compact(),
                )
                .on_hover_text(crate::shortcuts::shape_hint(
                    &self.tool_config.shortcuts,
                    shape,
                ))
                .clicked()
                {
                    self.activate_shortcut(crate::shortcuts::ToolShortcut::Shape(shape), commands);
                }
            } else if ellipse {
                self.tool_button(ui, ToolKind::Ellipse, "Ellipse", commands);
            }
            return;
        }
        let label = match self.tool {
            ToolKind::Rectangle => self.defaults.rectangle.shape.label(),
            ToolKind::Ellipse => "Ellipse",
            _ => "Shapes",
        };
        let mut response = crate::ribbon::tool(
            ui,
            label,
            matches!(self.tool, ToolKind::Rectangle | ToolKind::Ellipse),
            true,
            self.compact(),
        );
        if self.compact() && label == "Shapes" {
            response = response.on_hover_text(label);
        }
        if self.tool == ToolKind::Rectangle {
            response = response.on_hover_text(crate::shortcuts::shape_hint(
                &self.tool_config.shortcuts,
                self.defaults.rectangle.shape,
            ));
        } else if self.tool == ToolKind::Ellipse {
            response = response.on_hover_text(crate::shortcuts::tool_hint(
                &self.tool_config.shortcuts,
                self.tool,
                label,
            ));
        }
        egui::Popup::menu(&response).show(|ui| {
            for shape in shapes {
                if crate::icons::button(
                    ui,
                    shape.label(),
                    Some(
                        self.tool == ToolKind::Rectangle && self.defaults.rectangle.shape == shape,
                    ),
                )
                .on_hover_text(crate::shortcuts::shape_hint(
                    &self.tool_config.shortcuts,
                    shape,
                ))
                .clicked()
                {
                    self.activate_shortcut(crate::shortcuts::ToolShortcut::Shape(shape), commands);
                    ui.close();
                }
            }
            if ellipse
                && crate::icons::button(
                    ui,
                    "Ellipse",
                    Some(self.tool == ToolKind::Ellipse && !self.qr.borrow().active),
                )
                .on_hover_text(crate::shortcuts::tool_hint(
                    &self.tool_config.shortcuts,
                    ToolKind::Ellipse,
                    "Ellipse",
                ))
                .clicked()
            {
                self.qr.borrow_mut().deactivate();
                self.tool = ToolKind::Ellipse;
                commands.push(EditorCommand::ActivateTool { tool: self.tool });
                ui.close();
            }
        });
    }
    fn action_button(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        action: cookie_cutter_editor_protocol::EditorAction,
        separate_regions: bool,
    ) -> Option<EditorCommand> {
        let compact = self.compact();
        let height = if compact { 32. } else { 60. };
        if title == "divider" {
            crate::ribbon::divider(ui, compact);
            return None;
        }
        if title == "Close" {
            return crate::ribbon::action(ui, title, &self.tool_config.shortcuts, compact)
                .clicked()
                .then_some(EditorCommand::Closed);
        }
        let separate_choice = separate_regions
            .then(|| separate_region_action(title))
            .flatten();
        let mut selected_separate = None;
        let clicked =
            if (title == "Save" && self.tool_config.show_save_as) || separate_choice.is_some() {
                ui.allocate_ui_with_layout(
                    Vec2::new(crate::ribbon::action_width(title, compact) + 20., height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 0.;
                        let clicked =
                            crate::ribbon::action(ui, title, &self.tool_config.shortcuts, compact)
                                .clicked();
                        let (rect, menu) =
                            ui.allocate_exact_size(Vec2::new(20., height), egui::Sense::click());
                        let menu_label = format!("{title} menu");
                        menu.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                ui.is_enabled(),
                                &menu_label,
                            )
                        });
                        let p = if compact {
                            rect.center()
                        } else {
                            Pos2::new(rect.center().x, rect.top() + 49.)
                        };
                        crate::icons::paint(
                            ui.painter(),
                            egui::Rect::from_center_size(p, Vec2::splat(12.)),
                            "Menu arrow",
                            ui.visuals().text_color(),
                        );
                        crate::test_geometry::record(ui.ctx(), &menu_label, rect);
                        egui::Popup::menu(&menu).show(|ui| {
                            if title == "Save"
                                && self.tool_config.show_save_as
                                && crate::icons::button(ui, "Save as...", None)
                                    .on_hover_text(crate::shortcuts::action_hint(
                                        &self.tool_config.shortcuts,
                                        "Save as...",
                                    ))
                                    .clicked()
                            {
                                self.open_save_as();
                                ui.close();
                            }
                            if let Some((label, batch_action)) = separate_choice
                                && crate::icons::button(ui, label, None).clicked()
                            {
                                selected_separate = Some(batch_action);
                                ui.close();
                            }
                        });
                        clicked
                    },
                )
                .inner
            } else {
                crate::ribbon::action(ui, title, &self.tool_config.shortcuts, compact).clicked()
            };
        if let Some(action) = selected_separate {
            return Some(EditorCommand::Finalize {
                action,
                save_path: None,
            });
        }
        if !clicked {
            return None;
        }
        if title == "Save as..."
            || (action == cookie_cutter_editor_protocol::EditorAction::Save && self.save_as)
        {
            self.open_save_as();
            None
        } else {
            Some(EditorCommand::Finalize {
                action,
                save_path: None,
            })
        }
    }

    pub fn dragging_panel(&self) -> bool {
        self.panel_drag.is_some()
    }

    // Claim the press before egui can focus a field or change a slider, and
    // before the moved panel can expose the press location to the canvas.
    pub(super) fn route_panel_drag(&mut self, ctx: &egui::Context, events: &mut Vec<egui::Event>) {
        use egui::{Event, PointerButton};
        events.retain(|event| {
            if let Some((held, offset)) = self.panel_drag {
                match *event {
                    Event::PointerMoved(pos) => self.panel_position = Some(pos + offset),
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        ..
                    } => {
                        if !pressed && button == held {
                            self.panel_position = Some(pos + offset);
                            self.panel_drag = None;
                        }
                        return false;
                    }
                    Event::PointerGone => self.panel_drag = None,
                    _ => {}
                }
            } else if let Event::PointerButton {
                pos,
                button,
                pressed: true,
                modifiers,
            } = *event
                && (button == PointerButton::Secondary
                    || (button == PointerButton::Primary && modifiers.alt)
                    || self.grip_rect.contains(pos))
                && !ctx.input(|i| i.pointer.any_down())
                && ctx
                    .layer_id_at(pos)
                    .is_some_and(|layer| layer.id == egui::Id::new("toolbar"))
                && let Some(panel) = ctx.memory(|m| m.area_rect("toolbar"))
            {
                self.panel_drag = Some((button, panel.center_top() - pos));
                return false;
            }
            true
        });
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        scene: &CanvasState,
        commands: &mut Vec<EditorCommand>,
    ) {
        let separate_regions = self
            .tool_config
            .separate_region_actions_available(&scene.regions);
        let first = ctx.memory(|m| m.area_rect(egui::Id::new("toolbar")).is_none());
        let mut finalize = None;
        let selected = parameter_object(scene, self.tool);
        let screen = self.toolbar_screen.unwrap_or_else(|| ctx.content_rect());
        let initial_position = Pos2::new(screen.center().x, screen.top() + 12.0);
        let mut area = egui::Area::new("toolbar".into())
            .fade_in(false)
            .pivot(egui::Align2::CENTER_TOP)
            .default_pos(initial_position)
            .movable(false)
            .order(egui::Order::Middle);
        // Reapply during the first frame's sizing passes: the initial estimated
        // area width may have been constrained before the real width was known.
        if ctx.cumulative_frame_nr() == 0 {
            area = area.current_pos(initial_position);
        }
        if let Some(position) = self.panel_position {
            area = area.current_pos(position);
        }
        let compact = self.compact();
        area.show(ctx, |ui| {
            crate::ribbon::style(ui);
            if compact {
                ui.spacing_mut().item_spacing.y = 4.;
            }
            egui::Frame::new()
                .fill(Color32::from_rgb(35, 37, 38))
                .stroke(egui::Stroke::new(1.0_f32, Color32::from_gray(76)))
                .corner_radius(6)
                .inner_margin(if compact { 6 } else { 10 })
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 12,
                    spread: 0,
                    color: Color32::from_black_alpha(80),
                })
                .show(ui, |ui| {
                    let panel_width = (screen.width() - 48.0).clamp(160.0, 1300.0);
                    let (tool, mut values) = selected
                        .map_or((self.tool, self.defaults.clone()), |object| {
                            selected_tool_defaults(&self.defaults, object)
                        });
                    let before = values.clone();
                    if compact {
                        ui.set_max_width(panel_width);
                    } else {
                        ui.set_width(panel_width);
                    }
                    ui.horizontal_wrapped(|ui| {
                        // Keep the added highlight category and actions together
                        // at the existing 1280px ribbon breakpoint.
                        ui.spacing_mut().item_spacing.x = 2.;
                        self.grip_rect = crate::ribbon::grip(ui, compact);
                        self.tool_button(ui, ToolKind::Region, "Region", commands);
                        self.tool_button(ui, ToolKind::Pointer, "Select", commands);
                        if !self
                            .tool_config
                            .disabled_tools
                            .contains(&cookie_cutter_core::config::DisabledTool::Qr)
                            && crate::ribbon::tool(
                                ui,
                                "QR",
                                self.qr.borrow().active,
                                false,
                                compact,
                            )
                            .on_hover_text(crate::shortcuts::hint(
                                &self.tool_config.shortcuts,
                                ShortcutAction::Qr,
                                "Scan QR codes",
                            ))
                            .clicked()
                        {
                            self.activate_qr(commands);
                        }
                        let drawing_tools = [
                            ToolKind::Pencil,
                            ToolKind::Brush,
                            ToolKind::Ellipse,
                            ToolKind::Arrow,
                            ToolKind::Step,
                            ToolKind::Text,
                            ToolKind::Highlight,
                            ToolKind::BlurHighlight,
                            ToolKind::Blur,
                            ToolKind::Pixelate,
                            ToolKind::SmartCensor,
                            ToolKind::StrongBlur,
                            ToolKind::StrongPixelate,
                            ToolKind::Eraser,
                        ];
                        if drawing_tools
                            .into_iter()
                            .any(|tool| self.tool_enabled(tool))
                            || ShapeKind::ALL
                                .into_iter()
                                .any(|shape| self.tool_config.shape_enabled(shape))
                        {
                            crate::ribbon::divider(ui, compact);
                        }
                        self.tool_menu(
                            ui,
                            "Pen",
                            &[(ToolKind::Pencil, "Pencil"), (ToolKind::Brush, "Brush")],
                            commands,
                        );
                        self.shape_menu(ui, commands);
                        self.tool_button(ui, ToolKind::Arrow, "Arrow", commands);
                        self.tool_button(ui, ToolKind::Step, "Step", commands);
                        self.tool_button(ui, ToolKind::Text, "Text", commands);
                        self.tool_menu(
                            ui,
                            "Highlights",
                            &[
                                (ToolKind::Highlight, "Highlight"),
                                (ToolKind::BlurHighlight, "Blur highlight"),
                            ],
                            commands,
                        );
                        self.tool_menu(
                            ui,
                            "Privacy",
                            &[
                                (ToolKind::Blur, "Blur"),
                                (ToolKind::Pixelate, "Pixelate"),
                                (ToolKind::SmartCensor, "Censor"),
                                (ToolKind::StrongBlur, "Strong blur"),
                                (ToolKind::StrongPixelate, "Strong pixelate"),
                            ],
                            commands,
                        );
                        self.tool_button(ui, ToolKind::Eraser, "Eraser", commands);
                        crate::ribbon::divider(ui, compact);
                        if compact {
                            self.compact_controls(
                                ui,
                                tool,
                                &mut values,
                                !scene.selected_objects.is_empty(),
                                commands,
                            );
                            crate::ribbon::divider(ui, true);
                        }
                        let show_pin = self.tool_config.show_pin && self.rolling_pin_enabled;
                        let has_actions = self.tool_config.show_copy
                            || self.tool_config.show_save
                            || self.tool_config.show_save_as
                            || show_pin
                            || self.pantry_enabled;
                        let actions = [
                            (
                                "Copy",
                                cookie_cutter_editor_protocol::EditorAction::Copy,
                                self.tool_config.show_copy,
                            ),
                            (
                                "Save",
                                cookie_cutter_editor_protocol::EditorAction::Save,
                                self.tool_config.show_save,
                            ),
                            (
                                "Save as...",
                                cookie_cutter_editor_protocol::EditorAction::Save,
                                !self.tool_config.show_save && self.tool_config.show_save_as,
                            ),
                            (
                                "Pin",
                                cookie_cutter_editor_protocol::EditorAction::Pin,
                                show_pin,
                            ),
                            (
                                "Send to Pantry",
                                cookie_cutter_editor_protocol::EditorAction::SendToPantry,
                                self.pantry_enabled,
                            ),
                            (
                                "divider",
                                cookie_cutter_editor_protocol::EditorAction::Copy,
                                has_actions,
                            ),
                            (
                                "Close",
                                cookie_cutter_editor_protocol::EditorAction::Copy,
                                true,
                            ),
                        ]
                        .into_iter()
                        .filter(|(_, _, visible)| *visible)
                        .map(|(title, action, _)| {
                            let width = match title {
                                "divider" => 10.,
                                _ if (title == "Save" && self.tool_config.show_save_as)
                                    || (separate_regions
                                        && separate_region_action(title).is_some()) =>
                                {
                                    crate::ribbon::action_width(title, compact) + 20.
                                }
                                _ => crate::ribbon::action_width(title, compact),
                            };
                            (title, action, width)
                        })
                        .collect::<Vec<_>>();
                        if compact {
                            for (title, action, _) in actions {
                                if let Some(command) =
                                    self.action_button(ui, title, action, separate_regions)
                                {
                                    if matches!(command, EditorCommand::Closed) {
                                        commands.push(command);
                                    } else {
                                        finalize = Some(command);
                                    }
                                }
                            }
                            return;
                        }
                        let gap = ui.spacing().item_spacing.x;
                        let action_width = actions.iter().map(|(_, _, width)| width).sum::<f32>()
                            + gap * actions.len().saturating_sub(1) as f32;
                        let remaining = ui.available_size_before_wrap().x;
                        let width = if action_width <= remaining {
                            remaining
                        } else {
                            panel_width
                        };
                        // Keep the action group at the right edge when it moves
                        // to another row. Narrow panels get right-aligned rows
                        // in the same reading order as the full-width ribbon.
                        ui.allocate_ui_with_layout(
                            Vec2::new(width, 70.),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                let mut start = 0;
                                while start < actions.len() {
                                    let mut end = start + 1;
                                    let mut row_width = actions[start].2;
                                    while end < actions.len() {
                                        let next_width = row_width + gap + actions[end].2;
                                        // Keep the separator with Close when the row wraps.
                                        let required = if actions[end].0 == "divider" {
                                            next_width + gap + actions[end + 1].2
                                        } else {
                                            next_width
                                        };
                                        if required > width {
                                            break;
                                        }
                                        row_width = next_width;
                                        end += 1;
                                    }
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(width, 70.),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            // add_space does not add an item-spacing gap.
                                            ui.add_space((width - row_width).max(0.));
                                            for &(title, action, _) in &actions[start..end] {
                                                if let Some(command) = self.action_button(
                                                    ui,
                                                    title,
                                                    action,
                                                    separate_regions,
                                                ) {
                                                    if matches!(command, EditorCommand::Closed) {
                                                        commands.push(command);
                                                    } else {
                                                        finalize = Some(command);
                                                    }
                                                }
                                            }
                                        },
                                    );
                                    start = end;
                                }
                            },
                        );
                    });
                    if !compact {
                        ui.separator();
                        let history_width = if scene.selected_objects.is_empty() {
                            144.
                        } else {
                            234.
                        };
                        let padding_width = 352.;
                        if panel_width >= 900. {
                            ui.horizontal(|ui| {
                                let settings_width =
                                    (panel_width - padding_width - history_width - 16.).max(1.);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(settings_width, 32.),
                                    egui::Layout::left_to_right(egui::Align::Center)
                                        .with_main_wrap(true),
                                    |ui| {
                                        ui.set_min_width(settings_width);
                                        if !self.qr.borrow().active {
                                            profile_label(
                                                ui,
                                                self.profile,
                                                &self.tool_config.shortcuts,
                                            );
                                            parameters(ui, tool, &mut values);
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(padding_width, 36.),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| self.padding_control(ui, commands),
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(history_width, 32.),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        history(
                                            ui,
                                            !scene.selected_objects.is_empty(),
                                            &self.tool_config.shortcuts,
                                            commands,
                                        );
                                    },
                                );
                            });
                        } else {
                            ui.horizontal_wrapped(|ui| {
                                if !self.qr.borrow().active {
                                    profile_label(ui, self.profile, &self.tool_config.shortcuts);
                                    parameters(ui, tool, &mut values);
                                }
                            });
                            if panel_width >= padding_width + history_width + 8. {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(panel_width, 36.),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        history(
                                            ui,
                                            !scene.selected_objects.is_empty(),
                                            &self.tool_config.shortcuts,
                                            commands,
                                        );
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(padding_width, 36.),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| self.padding_control(ui, commands),
                                        );
                                    },
                                );
                            } else {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(panel_width, 36.),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| self.padding_control(ui, commands),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        history(
                                            ui,
                                            !scene.selected_objects.is_empty(),
                                            &self.tool_config.shortcuts,
                                            commands,
                                        );
                                    },
                                );
                            }
                        }
                    }
                    if values != before {
                        self.defaults = values.clone();
                        if let Some(object) = selected {
                            commands.push(EditorCommand::UpdateSelectedObjectDefaults {
                                object_id: object.id,
                                tool_defaults: Box::new(values),
                            });
                        } else {
                            self.defaults = values.clone();
                            commands.push(EditorCommand::UpdateToolDefaults {
                                tool_defaults: Box::new(values),
                            });
                        }
                    }
                    if self.text_active && !self.qr.borrow().active {
                        let id = egui::Id::new("annotation-text");
                        let mut edit_state =
                            egui::TextEdit::load_state(ctx, id).unwrap_or_default();
                        if self.focus_text {
                            let character = self
                                .text
                                .char_indices()
                                .take_while(|(byte, _)| *byte < self.cursor_byte)
                                .count();
                            edit_state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::one(
                                    egui::text::CCursor::new(character),
                                )));
                            edit_state.store(ctx, id);
                            ctx.memory_mut(|m| m.request_focus(id));
                            self.focus_text = false;
                        }
                        let output = egui::TextEdit::multiline(&mut self.text)
                            .id(id)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .show(ui);
                        if let Some(range) = output.cursor_range {
                            let cursor = self
                                .text
                                .char_indices()
                                .nth(range.primary.index)
                                .map_or(self.text.len(), |(i, _)| i);
                            if output.response.changed() {
                                commands.push(EditorCommand::TextEdited {
                                    output_name: name.into(),
                                    text: self.text.clone(),
                                    cursor_byte: cursor,
                                });
                            } else if cursor != self.cursor_byte {
                                commands.push(EditorCommand::TextCursorMoved {
                                    output_name: name.into(),
                                    cursor_byte: cursor,
                                });
                            }
                            self.cursor_byte = cursor;
                        }
                    }
                });
        });
        if self.dragging_panel() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        // Publish all text and style changes before the action consumes them.
        commands.extend(finalize);
        if let Some(error) = &self.dialog_error {
            let mut open = true;
            egui::Window::new("Save As unavailable").collapsible(false).open(&mut open).show(ctx, |ui| {
                ui.label(error);
                ui.label("Check that your desktop file chooser portal is running, then try Save As again.");
            });
            if !open {
                self.dialog_error = None;
            }
        }
        if first {
            ctx.request_discard("size toolbar before first presentation");
        }
    }
}

fn history(
    ui: &mut egui::Ui,
    selected: bool,
    bindings: &cookie_cutter_core::shortcuts::ShortcutBindings,
    commands: &mut Vec<EditorCommand>,
) {
    for (title, action) in [
        ("Redo", ShortcutAction::Redo),
        ("Undo", ShortcutAction::Undo),
    ] {
        if crate::icons::button(ui, title, None)
            .on_hover_text(crate::shortcuts::hint(bindings, action, title))
            .clicked()
        {
            commands.push(EditorCommand::InvokeShortcut { action });
        }
    }
    if selected {
        arrange(ui, commands);
    }
}
fn arrange(ui: &mut egui::Ui, commands: &mut Vec<EditorCommand>) {
    ovenling_ui::submenu(ui, "Arrange", |ui| {
        for (title, direction) in [
            (
                "Bring to front",
                cookie_cutter_editor_protocol::EditorDirection::Front,
            ),
            (
                "Raise",
                cookie_cutter_editor_protocol::EditorDirection::Forward,
            ),
            (
                "Lower",
                cookie_cutter_editor_protocol::EditorDirection::Backward,
            ),
            (
                "Bring to back",
                cookie_cutter_editor_protocol::EditorDirection::Back,
            ),
        ] {
            if crate::icons::button(ui, title, None).clicked() {
                commands.push(EditorCommand::Reorder { direction });
                ui.close();
            }
        }
    });
}

fn color(ui: &mut egui::Ui, title: &str, value: &mut HexColor, opacity: Option<&mut f64>) {
    ui.horizontal(|ui| {
        if !title.is_empty() {
            ui.label(title);
        }
        color_swatch(ui, title, value, opacity);
    });
    ui.add_space(8.);
}

fn color_swatch(ui: &mut egui::Ui, title: &str, value: &mut HexColor, opacity: Option<&mut f64>) {
    let hex = value.0.trim_start_matches('#');
    let mut bytes = [255_u8; 4];
    for (i, byte) in bytes.iter_mut().enumerate() {
        if let Some(part) = hex.get(i * 2..i * 2 + 2) {
            *byte = u8::from_str_radix(part, 16).unwrap_or(255);
        }
    }
    let mut hsva = egui::ecolor::Hsva::from_srgba_unmultiplied(bytes);
    if let Some(opacity) = opacity.as_deref() {
        // Configured RGBA alpha and separate opacity multiply in the renderer.
        hsva.a = (f64::from(bytes[3]) / 255. * *opacity).clamp(0., 1.) as f32;
    }
    // Retain the chosen hue for gray and transparent colors across frames.
    let picker_id = ui.id().with(("color-hsva", title));
    if let Some(previous) = ui
        .ctx()
        .data(|data| data.get_temp::<egui::ecolor::Hsva>(picker_id))
        && previous.to_srgba_unmultiplied()[..3] == bytes[..3]
        && previous.a == hsva.a
    {
        hsva = previous;
    }
    let original_alpha = hsva.a;
    let previous_size = ui.spacing().interact_size;
    ui.spacing_mut().interact_size = Vec2::splat(24.);
    let response = ovenling_ui::color_hsva(ui, &mut hsva)
        .on_hover_text(format!("Color and opacity · {:.0}%", hsva.a * 100.));
    crate::test_geometry::record(ui.ctx(), title, response.rect);
    ui.spacing_mut().interact_size = previous_size;
    if response.changed() {
        ui.ctx().data_mut(|data| data.insert_temp(picker_id, hsva));
        let [r, g, b, a] = hsva.to_srgba_unmultiplied();
        if let Some(opacity) = opacity {
            value.0 = format!("#{r:02x}{g:02x}{b:02x}");
            // Normalize encoded alpha only on edit, without rounding untouched opacity.
            if bytes[3] != 255 || hsva.a != original_alpha {
                *opacity = f64::from(hsva.a);
            }
        } else {
            value.0 = format!("#{r:02x}{g:02x}{b:02x}{a:02x}");
        }
    }
}

fn arrow_parameters(ui: &mut egui::Ui, arrow: &mut cookie_cutter_core::config::ArrowToolConfig) {
    let original = arrow.clone();
    let mut end_color = arrow
        .end_color
        .clone()
        .unwrap_or_else(|| arrow.color.clone());
    let mut end_opacity = arrow.end_opacity.unwrap_or(arrow.opacity);
    let mut end_size = arrow.end_head_size.unwrap_or(arrow.head_size);
    let before = (end_color.clone(), end_opacity, end_size);
    ui.vertical(|ui| {
        arrow_row(
            ui,
            "Start",
            &mut arrow.stroke_width,
            &mut arrow.opacity,
            &mut arrow.color,
            &mut arrow.start_head_style,
            &mut arrow.head_size,
        );
        ui.add_space(4.);
        arrow_row(
            ui,
            "End",
            &mut arrow.end_stroke_width,
            &mut end_opacity,
            &mut end_color,
            &mut arrow.head_style,
            &mut end_size,
        );
    });
    if *arrow != original || (end_color.clone(), end_opacity, end_size) != before {
        arrow.end_color = Some(end_color);
        arrow.end_opacity = Some(end_opacity);
        arrow.end_head_size = Some(end_size);
    }
}

fn arrow_row(
    ui: &mut egui::Ui,
    label: &'static str,
    width: &mut f64,
    opacity: &mut f64,
    color: &mut HexColor,
    head: &mut ArrowHead,
    size: &mut f64,
) {
    use crate::tool_parameters::Number;
    let response = ui
        .push_id(label, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add_sized(
                    Vec2::new(44., 24.),
                    egui::Label::new(egui::RichText::new(format!("{label}:")).strong()),
                );
                Number::new(
                    if label == "Start" {
                        "Start stroke"
                    } else {
                        "End stroke"
                    },
                    width,
                    0.,
                    512.,
                )
                .show(ui);
                ui.label("Color");
                color_swatch(ui, &format!("{label} color"), color, Some(opacity));
                ui.add_space(8.);
                ui.label("Head");
                egui::ComboBox::from_id_salt("head")
                    .icon(crate::icons::combo_icon)
                    .selected_text(head_label(*head))
                    .show_ui(ui, |ui| {
                        for value in [
                            ArrowHead::None,
                            ArrowHead::Filled,
                            ArrowHead::Open,
                            ArrowHead::Circle,
                            ArrowHead::Diamond,
                            ArrowHead::Bar,
                        ] {
                            ui.selectable_value(head, value, head_label(value));
                        }
                    });
                ui.add_space(8.);
                Number::new(
                    if label == "Start" {
                        "Start head size"
                    } else {
                        "End head size"
                    },
                    size,
                    1.,
                    2048.,
                )
                .show(ui);
            })
        })
        .inner
        .response;
    crate::test_geometry::record(ui.ctx(), &format!("Arrow {label} row"), response.rect);
}

fn profile_label(
    ui: &mut egui::Ui,
    profile: u8,
    bindings: &cookie_cutter_core::shortcuts::ShortcutBindings,
) {
    ui.add_sized(
        Vec2::new(72., 24.),
        egui::Label::new(if profile == 0 {
            "Default".to_owned()
        } else {
            format!("Profile {profile}")
        }),
    )
    .on_hover_text(crate::shortcuts::profile_hint(bindings));
    ui.add_space(8.);
}

fn parameters(ui: &mut egui::Ui, tool: ToolKind, d: &mut ToolDefaults) {
    if tool == ToolKind::Arrow {
        arrow_parameters(ui, &mut d.arrow);
        return;
    }
    for mut parameter in crate::tool_parameters::panel_numbers(tool, d) {
        parameter.show(ui);
    }
    match tool {
        ToolKind::Pencil => color(
            ui,
            "Color",
            &mut d.pencil.color,
            Some(&mut d.pencil.opacity),
        ),
        ToolKind::Brush => color(ui, "Color", &mut d.brush.color, Some(&mut d.brush.opacity)),
        ToolKind::Rectangle | ToolKind::Ellipse => {
            let s = if tool == ToolKind::Rectangle {
                &mut d.rectangle
            } else {
                &mut d.ellipse
            };
            color(
                ui,
                "Stroke color",
                &mut s.stroke_color,
                Some(&mut s.stroke_opacity),
            );
            color(ui, "Fill", &mut s.fill_color, Some(&mut s.fill_opacity));
        }
        ToolKind::Step => {
            color(ui, "Fill", &mut d.step.fill_color, None);
            color(ui, "Text color", &mut d.step.text_color, None);
        }
        ToolKind::Text => {
            color(ui, "Color", &mut d.text.color, Some(&mut d.text.opacity));
            ui.add_space(8.);
            crate::alignment::show(ui, &mut d.text.alignment, &mut d.text.vertical_alignment);
            egui::ComboBox::from_id_salt("weight")
                .icon(crate::icons::combo_icon)
                .selected_text(format!("{:?}", d.text.weight))
                .show_ui(ui, |ui| {
                    for weight in [
                        TextWeight::Light,
                        TextWeight::Normal,
                        TextWeight::Medium,
                        TextWeight::Semibold,
                        TextWeight::Bold,
                        TextWeight::Black,
                    ] {
                        ui.selectable_value(&mut d.text.weight, weight, format!("{weight:?}"));
                    }
                });
            ui.add_space(8.);
            font_family(ui, &mut d.text.font_family);
        }
        _ => {}
    }
}

impl Canvas {
    #[cfg(not(windows))]
    pub fn pixel_size(&self) -> [u32; 2] {
        self.size.map(|v| (v as f32 * self.scale).round() as u32)
    }
    /// Wayland keeps motion relative to the surface where the drag began.
    /// A shape endpoint can be on a different output by the next frame.
    #[cfg(not(windows))]
    pub(super) fn shape_drag_position(
        &self,
    ) -> Option<cookie_cutter_core::Point<cookie_cutter_core::GlobalLogical>> {
        if !self.canvas_buttons[0]
            || !matches!(
                self.toolbar.tool,
                ToolKind::Arrow | ToolKind::Rectangle | ToolKind::Ellipse
            )
        {
            return None;
        }
        let pos = self
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                egui::Event::PointerMoved(pos) => Some(*pos),
                _ => None,
            })
            .or_else(|| self.context.pointer_latest_pos())?;
        let origin = self.placement.logical_rect.min;
        Some(cookie_cutter_core::Point::new(
            origin.x + f64::from(pos.x),
            origin.y + f64::from(pos.y),
        ))
    }

    // A Wayland frame callback can take a refresh interval. Once the canvas
    // owns the drag, let the controller process motion while we wait. Keep
    // events for egui cursor feedback and never overtake a key or button.
    #[cfg(not(windows))]
    pub(super) fn forward_stroke_motion(&mut self, modifiers: egui::Modifiers) -> Result<()> {
        if !self.canvas_buttons[0]
            || !matches!(
                self.toolbar.tool,
                ToolKind::Pencil
                    | ToolKind::Brush
                    | ToolKind::Eraser
                    | ToolKind::SmartCensor
                    | ToolKind::Arrow
                    | ToolKind::Rectangle
                    | ToolKind::Ellipse
                    | ToolKind::Pointer
            )
            || !self.pending_keys.is_empty()
            || !self.outgoing.is_empty()
            || self.toolbar.panel_drag.is_some()
            || self.toolbar.qr.borrow().active
        {
            return Ok(());
        }
        while let Some(egui::Event::PointerMoved(pos)) = self.events.get(self.forwarded_motion) {
            emit(&EditorCommand::CanvasPointerMotion {
                output_name: self.name.clone(),
                x: f64::from(pos.x),
                y: f64::from(pos.y),
                shift: modifiers.shift,
                control: modifiers.ctrl,
                alt: modifiers.alt,
            })?;
            self.forwarded_motion += 1;
        }
        Ok(())
    }

    #[cfg(not(windows))]
    pub fn paint(
        &mut self,
        gpu: &graphics::Graphics,
        qh: Option<&QueueHandle<App>>,
        started: Instant,
        modifiers: egui::Modifiers,
        scene: &CanvasState,
        strokes: &[CanvasStrokeSegment],
    ) -> Result<FrameDamage> {
        gpu.current(self.window.as_ref().unwrap())?;
        if let (Some(source), Some(document)) = (&self.source, self.placement.document_rect) {
            let content_scale = f64::from(source.width) / document.width();
            let native = self.scale == 1.
                && source.known_opaque
                && self.size == [source.width, source.height]
                && document.width() == f64::from(source.width)
                && document.height() == f64::from(source.height)
                && document.min.x.fract() == 0.
                && document.min.y.fract() == 0.;
            self.content.set_native_preview(native);
            self.content.prepare_revision(
                &self.context,
                &scene.objects,
                source,
                document,
                content_scale,
                self.content_revision,
                self.texture.map(|capture| content::PreviewGpu {
                    gpu,
                    painter: self.painter.as_mut().unwrap(),
                    capture,
                }),
            )?;
        }
        let screen = Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(self.size[0] as f32, self.size[1] as f32),
        );
        let forwarded_motion = std::mem::take(&mut self.forwarded_motion);
        let mut events = std::mem::take(&mut self.events);
        self.toolbar.route_panel_drag(&self.context, &mut events);
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(started.elapsed().as_secs_f64()),
            events: events.clone(),
            modifiers,
            ..Default::default()
        };
        // Output scale is native DPI, not egui's user zoom. Changing zoom on
        // the first frame replaces screen_rect with a scaled default viewport.
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(self.scale);
        let mut commands = Vec::new();
        let output = self.context.run(input, |ctx| {
            commands.clear(); // A discarded sizing pass must not publish actions twice.
            crate::test_geometry::begin_pass(ctx);
            let painter = ctx.layer_painter(egui::LayerId::background());
            let background = || painter.rect_filled(screen, 0., Color32::from_rgb(24, 24, 28));
            if let Some(texture) = self.texture {
                let document = self.placement.document_rect.unwrap();
                let fitted = cookie_cutter_editor_protocol::fit_document_to_canvas(
                    document,
                    f64::from(self.size[0]),
                    f64::from(self.size[1]),
                );
                let target = Rect::from_min_max(
                    Pos2::new(fitted.min.x as f32, fitted.min.y as f32),
                    Pos2::new(fitted.max.x as f32, fitted.max.y as f32),
                );
                let now = ctx.input(|i| i.time);
                let animation = self.padding_animation.borrow();
                let padded_regions = animation.regions(scene, &self.captured_outputs, now);
                self.content.opaque_preview = target == screen
                    && self.source.as_ref().is_some_and(|s| s.known_opaque)
                    && self.content.opaque_base(&scene.objects);
                if !self.content.opaque_preview {
                    background();
                }
                let preview = content::Preview {
                    scene,
                    padded_regions: &padded_regions,
                };
                if animation.moving(now) {
                    ctx.request_repaint();
                }
                self.content.paint(
                    &painter,
                    texture,
                    &scene.objects,
                    document,
                    target,
                    Some(preview),
                );
                content::chrome(
                    &painter,
                    &self.editor,
                    preview,
                    strokes,
                    document,
                    target,
                    started.elapsed().as_secs_f32(),
                );
            } else {
                background();
            }
            self.toolbar.show(ctx, &self.name, scene, &mut commands);
            if let Some(document) = self.placement.document_rect {
                let fitted = cookie_cutter_editor_protocol::fit_document_to_canvas(
                    document,
                    f64::from(self.size[0]),
                    f64::from(self.size[1]),
                );
                let target = Rect::from_min_max(
                    Pos2::new(fitted.min.x as f32, fitted.min.y as f32),
                    Pos2::new(fitted.max.x as f32, fitted.max.y as f32),
                );
                self.toolbar.qr.borrow_mut().canvas(
                    ctx,
                    document,
                    target,
                    &self.toolbar.qr_defaults,
                    &self.toolbar.tool_config.shortcuts,
                );
                let rotating = self.hovered
                    && !self.toolbar.qr.borrow().active
                    && crate::rotation_cursor::paint(
                        ctx,
                        self.toolbar.tool,
                        &self.editor,
                        scene,
                        document,
                        target,
                        self.toolbar.has_dialog(),
                    );
                if !rotating && !self.toolbar.qr.borrow().active {
                    crate::brush_cursor::paint(
                        ctx,
                        self.toolbar.tool,
                        &self.toolbar.defaults,
                        target,
                        fitted.width() / document.width(),
                        self.toolbar.has_dialog(),
                    );
                }
                let hover = if self.hovered && !self.toolbar.qr.borrow().active {
                    crate::region_hover::target(
                        ctx,
                        self.toolbar.tool,
                        &self.region_targets,
                        &scene.regions,
                        &scene.selected_regions,
                        document,
                        target,
                        self.toolbar.has_dialog(),
                    )
                } else {
                    None
                };
                let now = ctx.input(|i| i.time);
                let mut animation = self.hover_animation.borrow_mut();
                if self.hovered {
                    animation.update(hover, now);
                }
                if let Some(bounds) = animation.sample(now) {
                    crate::region_hover::paint_bounds(
                        ctx,
                        &self.editor.target_highlight_color,
                        bounds,
                        document,
                        target,
                    );
                }
                if animation.moving(now) {
                    ctx.request_repaint();
                }
            }
            if let Some(notice) = &scene.notice {
                egui::Area::new("notice".into())
                    .anchor(egui::Align2::CENTER_BOTTOM, Vec2::new(0., -24.))
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(notice);
                        });
                    });
            }
        });
        // Commands are published only after the final egui layout pass.
        crate::test_geometry::report(&self.context, &self.name);
        self.outgoing.extend(commands);
        // TextEdited must precede Ctrl+Enter even when both arrived before a frame.
        self.outgoing.append(&mut self.pending_keys);
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                self.copied_text = Some(text.clone());
            }
        }
        self.cursor_icon = output.platform_output.cursor_icon;
        self.route_canvas_events(
            &events[forwarded_motion..],
            modifiers,
            started.elapsed().as_millis() as u32,
            scene,
        )?;
        self.repaint_at = output
            .viewport_output
            .values()
            .map(|v| v.repaint_delay)
            .min()
            .and_then(|delay| Instant::now().checked_add(delay));
        if let Some(settle) = self.content.settle_at {
            self.repaint_at = Some(self.repaint_at.map_or(settle, |t| t.min(settle)));
        }
        let primitives = self
            .context
            .tessellate(output.shapes, output.pixels_per_point);
        let size = self.pixel_size();
        let painter = self.painter.as_mut().unwrap();
        let age = gpu.buffer_age(self.window.as_ref().unwrap());
        let damage = if gpu.software || age > 0 {
            self.history.paint(
                painter,
                size,
                output.pixels_per_point,
                primitives,
                &output.textures_delta,
                age,
            )
        } else {
            self.history = Default::default();
            painter.paint_and_update_textures(
                size,
                output.pixels_per_point,
                &primitives,
                &output.textures_delta,
            );
            FrameDamage::Full
        };
        self.dirty = false;
        if matches!(damage, FrameDamage::Unchanged) {
            // There will be no frame callback to pace immediate egui retries.
            let next = Instant::now() + std::time::Duration::from_millis(8);
            self.repaint_at = self.repaint_at.map(|at| at.max(next));
            return Ok(damage);
        }
        gpu.flush_draw();
        if let Some(qh) = qh {
            self.layer
                .wl_surface()
                .frame(qh, FrameCallbackData(self.layer.wl_surface().clone()));
            self.pending_frame = true;
        }
        Ok(damage)
    }
    pub(super) fn route_canvas_events(
        &mut self,
        events: &[egui::Event],
        modifiers: egui::Modifiers,
        time: u32,
        scene: &CanvasState,
    ) -> Result<()> {
        if self.toolbar.qr.borrow().active {
            return Ok(());
        }
        for event in events {
            let command = match event {
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if !self.toolbar.has_dialog()
                    && self.placement.document_rect.is_some()
                    && self
                        .context
                        .pointer_hover_pos()
                        .is_some_and(|pos| crate::brush_cursor::on_canvas(&self.context, pos)) =>
                {
                    if self.toolbar.tool == ToolKind::Region {
                        if let Some(command) =
                            self.toolbar.scroll_padding(&self.context, *unit, delta.y)
                        {
                            self.outgoing.push(command);
                        }
                        continue;
                    }
                    let selected = parameter_object(scene, self.toolbar.tool);
                    let (tool, mut values) = selected.map_or(
                        (self.toolbar.tool, self.toolbar.defaults.clone()),
                        |object| selected_tool_defaults(&self.toolbar.defaults, object),
                    );
                    if crate::tool_parameters::scroll(
                        &self.context,
                        tool,
                        &mut values,
                        *unit,
                        delta.y,
                        *modifiers,
                    ) {
                        self.toolbar.defaults = values.clone();
                        if let Some(object) = selected {
                            Some(EditorCommand::UpdateSelectedObjectDefaults {
                                object_id: object.id,
                                tool_defaults: Box::new(values),
                            })
                        } else {
                            self.toolbar.defaults = values.clone();
                            Some(EditorCommand::UpdateToolDefaults {
                                tool_defaults: Box::new(values),
                            })
                        }
                    } else {
                        None
                    }
                }
                egui::Event::PointerMoved(pos)
                    if self.canvas_buttons.iter().any(|v| *v)
                        || self
                            .context
                            .layer_id_at(*pos)
                            .is_none_or(|layer| layer.order == egui::Order::Background) =>
                {
                    Some(EditorCommand::CanvasPointerMotion {
                        output_name: self.name.clone(),
                        x: f64::from(pos.x),
                        y: f64::from(pos.y),
                        shift: modifiers.shift,
                        control: modifiers.ctrl,
                        alt: modifiers.alt,
                    })
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    let (index, button) = match button {
                        egui::PointerButton::Primary => (0, 1),
                        egui::PointerButton::Middle => (1, 2),
                        egui::PointerButton::Secondary => (2, 3),
                        _ => continue,
                    };
                    if *pressed
                        && self
                            .context
                            .layer_id_at(*pos)
                            .is_none_or(|layer| layer.order == egui::Order::Background)
                    {
                        self.canvas_buttons[index] = true;
                        Some(EditorCommand::CanvasPointerPress {
                            output_name: self.name.clone(),
                            x: f64::from(pos.x),
                            y: f64::from(pos.y),
                            time,
                            button,
                            shift: modifiers.shift,
                            control: modifiers.ctrl,
                            alt: modifiers.alt,
                        })
                    } else if !pressed && self.canvas_buttons[index] {
                        self.canvas_buttons[index] = false;
                        Some(EditorCommand::CanvasPointerRelease {
                            output_name: self.name.clone(),
                            x: f64::from(pos.x),
                            y: f64::from(pos.y),
                            time,
                            button,
                            shift: modifiers.shift,
                            control: modifiers.ctrl,
                            alt: modifiers.alt,
                        })
                    } else {
                        None
                    }
                }
                egui::Event::PointerGone => Some(EditorCommand::CanvasPointerLeave),
                _ => None,
            };
            if let Some(command) = command {
                self.outgoing.push(command);
            }
        }
        Ok(())
    }
}

fn parameter_object(
    scene: &CanvasState,
    _tool: ToolKind,
) -> Option<&cookie_cutter_core::SceneObject> {
    let id = scene
        .editing_object
        .or_else(|| (scene.selected_objects.len() == 1).then(|| scene.selected_objects[0]));
    scene.objects.iter().find(|o| Some(o.id) == id)
}

fn selected_tool_defaults(
    base: &ToolDefaults,
    object: &cookie_cutter_core::SceneObject,
) -> (ToolKind, ToolDefaults) {
    let mut defaults = base.clone();
    let payload = &object.payload;
    let tool = match payload {
        SceneObjectPayload::Pencil(pencil) => {
            defaults.pencil.width = pencil.width;
            defaults.pencil.opacity = f64::from(pencil.color.alpha);
            defaults.pencil.color = opaque_hex(pencil.color);
            defaults.pencil.smoothing = pencil.smoothing;
            defaults.pencil.cap = match pencil.cap {
                CapStyle::Square => StrokeCap::Square,
                CapStyle::Round => StrokeCap::Round,
            };
            ToolKind::Pencil
        }
        SceneObjectPayload::Brush(brush) => {
            defaults.brush.size = brush.size;
            defaults.brush.hardness = brush.hardness;
            defaults.brush.opacity = f64::from(brush.color.alpha);
            defaults.brush.color = opaque_hex(brush.color);
            ToolKind::Brush
        }
        SceneObjectPayload::Rectangle(shape) | SceneObjectPayload::Ellipse(shape) => {
            let config = if matches!(payload, SceneObjectPayload::Rectangle(_)) {
                &mut defaults.rectangle
            } else {
                &mut defaults.ellipse
            };
            config.shape = shape.shape;
            config.sides = shape.sides;
            config.stroke_width = shape.stroke_width;
            config.stroke_opacity = f64::from(shape.stroke_color.alpha);
            config.stroke_color = opaque_hex(shape.stroke_color);
            config.fill_opacity = f64::from(shape.fill_color.alpha);
            config.fill_color = opaque_hex(shape.fill_color);
            config.corner_radius = shape.corner_radius;
            if matches!(payload, SceneObjectPayload::Rectangle(_)) {
                ToolKind::Rectangle
            } else {
                ToolKind::Ellipse
            }
        }
        SceneObjectPayload::Arrow(arrow) => {
            defaults.arrow.stroke_width = arrow.stroke_width;
            defaults.arrow.end_stroke_width = arrow.end_stroke_width;
            defaults.arrow.start_head_style = arrow.start_head;
            defaults.arrow.opacity = f64::from(arrow.stroke_color.alpha);
            defaults.arrow.color = opaque_hex(arrow.stroke_color);
            defaults.arrow.end_color =
                Some(opaque_hex(arrow.end_color.unwrap_or(arrow.stroke_color)));
            defaults.arrow.end_opacity = Some(f64::from(
                arrow.end_color.unwrap_or(arrow.stroke_color).alpha,
            ));
            defaults.arrow.end_head_size = arrow.end_head_size;
            defaults.arrow.head_size = arrow.head_size;
            defaults.arrow.head_style = arrow.end_head;
            ToolKind::Arrow
        }
        SceneObjectPayload::Step(step) => {
            defaults.step.diameter =
                object.local_bounds.width() * object.transform.xx.hypot(object.transform.yx);
            defaults.step.fill_color = rgba_hex_value(step.fill_color);
            defaults.step.text_color = rgba_hex_value(step.text_color);
            ToolKind::Step
        }
        SceneObjectPayload::Text(text) => {
            defaults.text.font_family.clone_from(&text.font_family);
            defaults.text.font_size = text.font_size;
            defaults.text.alignment = text.alignment;
            defaults.text.vertical_alignment = text.vertical_alignment;
            defaults.text.weight = text.weight;
            defaults.text.opacity = f64::from(text.color.alpha);
            defaults.text.color = opaque_hex(text.color);
            ToolKind::Text
        }
        SceneObjectPayload::Highlight {
            opacity,
            corner_radius,
        } => {
            defaults.highlight.opacity = *opacity;
            defaults.highlight.corner_radius = *corner_radius;
            ToolKind::Highlight
        }
        SceneObjectPayload::BlurHighlight {
            radius,
            corner_radius,
        } => {
            defaults.blur_highlight.radius = *radius;
            defaults.blur_highlight.corner_radius = *corner_radius;
            ToolKind::BlurHighlight
        }
        SceneObjectPayload::Blur { radius } => {
            defaults.blur.radius = *radius;
            ToolKind::Blur
        }
        SceneObjectPayload::SmartCensor => ToolKind::SmartCensor,
        SceneObjectPayload::Pixelate { block_size, .. } => {
            defaults.pixelate.block_size = *block_size;
            ToolKind::Pixelate
        }
        SceneObjectPayload::StrongBlur { .. } => ToolKind::StrongBlur,
        SceneObjectPayload::StrongPixelate { .. } => ToolKind::StrongPixelate,
        SceneObjectPayload::Eraser {
            width, hardness, ..
        } => {
            defaults.eraser.width = *width;
            defaults.eraser.hardness = *hardness;
            ToolKind::Eraser
        }
    };
    (tool, defaults)
}

fn opaque_hex(color: Rgba) -> HexColor {
    HexColor(format!(
        "#{:02x}{:02x}{:02x}",
        color_channel(color.red),
        color_channel(color.green),
        color_channel(color.blue)
    ))
}

fn rgba_hex_value(color: Rgba) -> HexColor {
    HexColor(format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        color_channel(color.red),
        color_channel(color.green),
        color_channel(color.blue),
        color_channel(color.alpha)
    ))
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "validated scene channels are clamped and rounded into an exact hexadecimal byte"
)]
fn color_channel(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn head_label(head: ArrowHead) -> &'static str {
    match head {
        ArrowHead::None => "None",
        ArrowHead::Filled => "Normal",
        ArrowHead::Open => "Open",
        ArrowHead::Circle => "Circle",
        ArrowHead::Diamond => "Diamond",
        ArrowHead::Bar => "Bar",
    }
}
fn font_family(ui: &mut egui::Ui, family: &mut String) {
    ui.horizontal(|ui| {
        ui.label("Family");
        let id = ui.make_persistent_id("font-query");
        let mut query = ui
            .ctx()
            .data_mut(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| family.clone());
        let edit_id = id.with("edit");
        let focused = ui.memory(|m| m.has_focus(edit_id));
        let down =
            focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
        let up =
            focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
        let accept =
            focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let mut edit = egui::TextEdit::singleline(&mut query)
            .id(edit_id)
            .desired_width(280.)
            .min_size(Vec2::new(280., 28.))
            .margin(egui::Margin::symmetric(6, 5))
            .hint_text("Search fonts…")
            .show(ui);
        let response = &edit.response;
        crate::test_geometry::record(ui.ctx(), "Font family", response.rect);
        let popup_id = id.with("results");
        let index_id = id.with("index");
        if response.gained_focus() {
            edit.state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(query.chars().count()),
                )));
            edit.state.store(ui.ctx(), response.id);
        }
        if response.gained_focus() || response.changed() || response.clicked() {
            egui::Popup::open_id(ui.ctx(), popup_id);
            ui.ctx().data_mut(|d| d.insert_temp(index_id, 0_usize));
        }
        let needle = query.to_lowercase();
        let matches: Vec<_> = crate::tool_parameters::font_families()
            .iter()
            .filter(|name| name.to_lowercase().contains(&needle))
            .collect();
        let mut index = ui
            .ctx()
            .data_mut(|d| d.get_temp::<usize>(index_id))
            .unwrap_or(0)
            .min(matches.len().saturating_sub(1));
        let previous_index = index;
        if focused {
            if down {
                index = (index + 1).min(matches.len().saturating_sub(1));
            }
            if up {
                index = index.saturating_sub(1);
            }
            if accept && let Some(name) = matches.get(index) {
                *family = (*name).clone();
                query = family.clone();
                response.surrender_focus();
                egui::Popup::close_id(ui.ctx(), popup_id);
            }
        }
        let popup = egui::Popup::from_response(response)
            .id(popup_id)
            .open_memory(None)
            // The anchor's release must not dismiss the menu opened on focus.
            .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
            .show(|ui| {
                ui.set_min_width(280.);
                egui::ScrollArea::vertical()
                    .max_height(240.)
                    .show(ui, |ui| {
                        for (row, name) in matches.iter().enumerate() {
                            let item = ui.selectable_label(index == row, *name);
                            crate::test_geometry::record(
                                ui.ctx(),
                                &format!("Font result: {name}"),
                                item.rect,
                            );
                            if index == row && index != previous_index {
                                item.scroll_to_me(Some(egui::Align::Center));
                            }
                            if item.clicked() {
                                *family = (*name).clone();
                                query = family.clone();
                                response.surrender_focus();
                                ui.close();
                            }
                        }
                        if matches.is_empty() {
                            ui.label("No matching fonts");
                        }
                    });
            });
        if let Some(popup) = popup
            && ui.input(|i| {
                i.pointer.any_click()
                    && i.pointer.interact_pos().is_some_and(|pos| {
                        !response.rect.contains(pos) && !popup.response.rect.contains(pos)
                    })
            })
        {
            egui::Popup::close_id(ui.ctx(), popup_id);
        }
        if !response.has_focus() && !egui::Popup::is_id_open(ui.ctx(), popup_id) {
            query = family.clone();
        }
        ui.ctx().data_mut(|d| {
            d.insert_temp(id, query);
            d.insert_temp(index_id, index);
        });
    });
}

#[cfg(test)]
mod toolbar_tests {
    use super::*;

    fn press_shortcut(
        toolbar: &mut Toolbar,
        keysym: Keysym,
        modifiers: egui::Modifiers,
        commands: &mut Vec<EditorCommand>,
    ) -> bool {
        if toolbar.has_dialog() {
            return false;
        }
        let Some(action) = toolbar.resolve_shortcut(keysym.raw(), modifiers, false) else {
            return false;
        };
        toolbar.invoke_shortcut(action, commands);
        true
    }

    fn bootstrap() -> EditorBootstrap {
        EditorBootstrap {
            editor: cookie_cutter_core::config::EditorConfig::default(),
            pantry: Default::default(),
            rolling_pin: Default::default(),
            region_targets: vec![],
            output_names: vec![],
            canvas_outputs: vec![],
            active_tool: ToolKind::Region,
            tool_defaults: ToolDefaults::default(),
            profiles: cookie_cutter_core::config::ToolProfiles::default().tools(),
            save_as: false,
            maximum_frame_bytes: 1024,
        }
    }

    fn toolbar() -> Toolbar {
        // Exercise the full set of actions, including opt-in pinning.
        let mut config = bootstrap();
        config.rolling_pin.enable = true;
        Toolbar::new(&config)
    }

    #[test]
    fn both_layouts_hide_integration_actions_until_enabled() {
        use cookie_cutter_core::config::ToolbarLayout;
        for layout in [ToolbarLayout::Spacious, ToolbarLayout::Compact] {
            for pin in [false, true] {
                for pantry in [false, true] {
                    let mut config = bootstrap();
                    assert!(!config.rolling_pin.enable && !config.pantry.enable);
                    config.editor.toolbar_layout = layout;
                    config.rolling_pin.enable = pin;
                    config.pantry.enable = pantry;
                    let mut toolbar = Toolbar::new(&config);
                    let ctx = crate::ui_fonts::context();
                    for _ in 0..3 {
                        frame(&ctx, &mut toolbar, 1440., vec![]);
                    }
                    let geometry = ctx.data(|d| {
                        d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                            "test-geometry",
                        ))
                        .unwrap()
                    });
                    assert_eq!(geometry.contains_key("Pin"), pin);
                    assert_eq!(geometry.contains_key("Send to Pantry"), pantry);
                    assert_eq!(
                        geometry.contains_key("Region label"),
                        layout == ToolbarLayout::Spacious
                    );
                }
            }
        }
    }

    #[test]
    fn compact_tool_options_and_wrapped_actions_stay_on_screen() {
        for width in [380., 720., 1280.] {
            let ctx = crate::ui_fonts::context();
            let mut t = toolbar();
            t.tool_config.toolbar_layout = cookie_cutter_core::config::ToolbarLayout::Compact;
            t.tool = ToolKind::Arrow;
            let original = t.defaults.clone();
            for _ in 0..3 {
                frame(&ctx, &mut t, width, vec![]);
            }
            let screen = ctx.content_rect();
            for key in [
                "Region",
                "Tool settings",
                "Padding",
                "Undo",
                "Copy",
                "Save menu",
                "Pin",
                "Close",
            ] {
                let r = rect(&ctx, key);
                assert!(
                    screen.contains_rect(r),
                    "{width}: {key} {r:?} outside {screen:?}"
                );
            }
            click_widget(&ctx, &mut t, "Tool settings", width);
            for _ in 0..3 {
                frame(&ctx, &mut t, width, vec![]);
            }
            for key in ["Start stroke", "Start color", "End stroke", "End color"] {
                let r = rect(&ctx, key);
                assert!(
                    screen.contains_rect(r),
                    "{width}: {key} {r:?} outside {screen:?}"
                );
            }
            assert_eq!(t.defaults, original);
        }
    }

    #[test]
    fn compact_toolbar_fits_one_row_and_keeps_controls_live() {
        let ctx = crate::ui_fonts::context();
        let mut t = toolbar();
        t.tool_config.toolbar_layout = cookie_cutter_core::config::ToolbarLayout::Compact;
        t.pantry_enabled = true;
        for _ in 0..3 {
            frame(&ctx, &mut t, 1280., vec![]);
        }
        let bounds = ctx
            .memory(|m| m.area_rect(egui::Id::new("toolbar")))
            .unwrap();
        assert!(
            bounds.height() <= 56. && bounds.width() < 1100.,
            "{bounds:?}"
        );
        for key in [
            "Drag panel",
            "Region",
            "Pen",
            "Tool settings",
            "Padding",
            "Undo",
            "Redo",
            "Save menu",
            "Pin",
            "Send to Pantry",
            "Close",
        ] {
            let button = rect(&ctx, key);
            assert!(
                bounds.contains_rect(button) && (button.center().y - bounds.center().y).abs() < 3.,
                "{key} {button:?} {bounds:?}"
            );
        }
        assert!(matches!(
            click_widget(&ctx, &mut t, "Undo", 1280.).as_slice(),
            [EditorCommand::InvokeShortcut {
                action: ShortcutAction::Undo
            }]
        ));
        click_widget(&ctx, &mut t, "Padding", 1280.);
        for _ in 0..3 {
            frame(&ctx, &mut t, 1280., vec![]);
        }
        assert!(matches!(
            click_widget(&ctx, &mut t, "Padding 16", 1280.).as_slice(),
            [EditorCommand::SetExportPadding { pixels: 16 }]
        ));
        assert!(matches!(
            click_widget(&ctx, &mut t, "Copy", 1280.).as_slice(),
            [EditorCommand::Finalize { .. }]
        ));
    }

    #[test]
    fn rolling_pin_enable_controls_pin_actions_without_probing_the_executable() {
        use cookie_cutter_core::{CaptureRegion, Rect as CoreRect};
        for enabled in [false, true] {
            for show_pin in [false, true] {
                let mut values = serde_json::to_value(bootstrap()).unwrap();
                values["rolling_pin"] = serde_json::json!({
                    "enable": enabled,
                    "command": "/does-not-exist/rolling-pin"
                });
                values["editor"]["show_pin"] = serde_json::json!(show_pin);
                let bootstrap: EditorBootstrap = serde_json::from_value(values).unwrap();
                let mut toolbar = Toolbar::new(&bootstrap);
                let ctx = crate::ui_fonts::context();
                let regions = [0., 100.]
                    .map(|x| {
                        CaptureRegion::new(CoreRect::from_xywh(x, 300., 50., 50.).unwrap()).unwrap()
                    })
                    .to_vec();
                ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-regions"), regions));
                for _ in 0..2 {
                    frame(&ctx, &mut toolbar, 1280., vec![]);
                }
                let geometry = ctx.data(|data| {
                    data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                        "test-geometry",
                    ))
                    .unwrap()
                });
                for label in ["Pin", "Pin menu"] {
                    assert_eq!(
                        geometry.contains_key(label),
                        enabled && show_pin,
                        "{enabled}, {show_pin}: {label}"
                    );
                }
                for label in ["Copy", "Save", "Close"] {
                    assert!(geometry.contains_key(label));
                }
                let mut commands = Vec::new();
                assert_eq!(
                    press_shortcut(
                        &mut toolbar,
                        Keysym::p,
                        egui::Modifiers::CTRL,
                        &mut commands
                    ),
                    enabled
                );
                assert_eq!(commands.len(), usize::from(enabled));
                commands.clear();
                toolbar.invoke_shortcut(ShortcutAction::Pin, &mut commands);
                assert_eq!(commands.len(), usize::from(enabled));
                assert_eq!(toolbar.tool_config.show_pin, show_pin);
            }
        }
    }
    #[test]
    fn qr_ignores_profile_shortcuts_until_an_annotation_tool_is_selected() {
        let mut toolbar = toolbar();
        let profile = toolbar.profiles[3].clone();
        toolbar.apply_profile(3, &profile);
        let mut commands = Vec::new();
        toolbar.activate_qr(&mut commands);
        commands.clear();
        for index in 0..=9 {
            toolbar.request_profile(index, &mut commands);
        }
        assert!(
            commands.is_empty(),
            "QR queued {} drawing profile changes",
            commands.len()
        );
        assert_eq!(toolbar.profile, 3);
        assert!(toolbar.qr.borrow().active);
        toolbar.activate_shortcut(
            crate::shortcuts::ToolShortcut::Tool(ToolKind::Pencil),
            &mut commands,
        );
        commands.clear();
        toolbar.request_profile(1, &mut commands);
        assert!(matches!(
            commands.as_slice(),
            [EditorCommand::SelectProfile { index: 1, .. }]
        ));
    }

    #[test]
    fn qr_appearance_always_uses_the_default_settings() {
        let mut toolbar = toolbar();
        toolbar.defaults.qr.color = HexColor("#f1956380".into());
        // Start a capture with a nonstandard default and an older per-profile
        // QR value, which must not replace the scanner's global appearance.
        let bootstrap = EditorBootstrap {
            editor: toolbar.tool_config.clone(),
            pantry: Default::default(),
            rolling_pin: Default::default(),
            region_targets: vec![],
            output_names: vec![],
            canvas_outputs: vec![],
            active_tool: ToolKind::Region,
            tool_defaults: toolbar.defaults.clone(),
            profiles: toolbar.profiles[1..].to_vec(),
            save_as: false,
            maximum_frame_bytes: 1024,
        };
        let mut toolbar = Toolbar::new(&bootstrap);
        let mut profile = toolbar.profiles[3].clone();
        profile.qr.color = HexColor("#1122ff".into());
        toolbar.apply_profile(3, &profile);
        toolbar.activate_qr(&mut Vec::new());
        assert_eq!(toolbar.defaults.qr.color.0, "#f1956380");
        assert_eq!(
            toolbar.profile, 3,
            "entering QR must preserve the drawing profile"
        );
    }

    #[test]
    fn configured_qr_starts_the_scanner_and_disabled_qr_falls_back_to_region() {
        for disabled in [false, true] {
            let config = cookie_cutter_core::Config::from_toml(&format!(
                "[editor]\ndefault_tool = 'qr'\ndisabled_tools = [{}]",
                if disabled { "'qr'" } else { "" }
            ))
            .unwrap();
            let document = cookie_cutter_core::EditorDocument::from_config(&config).unwrap();
            let shared_qr: Rc<RefCell<crate::qr::State>> = Rc::default();
            let toolbar = Toolbar::with_qr(
                &EditorBootstrap {
                    editor: config.editor,
                    pantry: config.pantry,
                    rolling_pin: config.rolling_pin,
                    region_targets: vec![],
                    output_names: vec![],
                    canvas_outputs: vec![],
                    active_tool: document.active_tool,
                    tool_defaults: config.tools,
                    profiles: config.profiles.tools(),
                    save_as: false,
                    maximum_frame_bytes: 1024,
                },
                shared_qr.clone(),
            );
            assert!(Rc::ptr_eq(&toolbar.qr, &shared_qr));
            assert_eq!(shared_qr.borrow().active, !disabled);
            assert_eq!(toolbar.qr.borrow().active, !disabled);
            assert_eq!(
                toolbar.tool,
                if disabled {
                    ToolKind::Region
                } else {
                    ToolKind::Pointer
                }
            );
        }
    }

    #[test]
    fn region_wheel_steps_through_padding_presets_and_stops_at_limits() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        for (delta, pixels) in [
            (1., 4),
            (1., 8),
            (1., 16),
            (1., 32),
            (1., 48),
            (1., 64),
            (1., 128),
            (-1., 64),
            (-1., 48),
            (-1., 32),
            (-1., 16),
            (-1., 8),
            (-1., 4),
            (-1., 0),
            (2., 8),
            (100., 128),
        ] {
            assert!(matches!(
                toolbar.scroll_padding(&ctx, egui::MouseWheelUnit::Line, delta),
                Some(EditorCommand::SetExportPadding { pixels: actual }) if actual == pixels
            ));
            assert_eq!(toolbar.export_padding_pixels, pixels);
        }
        assert!(
            toolbar
                .scroll_padding(&ctx, egui::MouseWheelUnit::Line, 1.)
                .is_none()
        );
        toolbar.export_padding_pixels = 0;
        assert!(
            toolbar
                .scroll_padding(&ctx, egui::MouseWheelUnit::Line, -1.)
                .is_none()
        );
    }
    #[test]
    fn region_smooth_wheel_accumulates_until_the_next_padding_preset() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        for delta in [f32::NAN, f32::INFINITY, 0., 5., 5.] {
            assert!(
                toolbar
                    .scroll_padding(&ctx, egui::MouseWheelUnit::Point, delta)
                    .is_none()
            );
            assert_eq!(toolbar.export_padding_pixels, 0);
        }
        assert!(matches!(
            toolbar.scroll_padding(&ctx, egui::MouseWheelUnit::Point, 5.),
            Some(EditorCommand::SetExportPadding { pixels: 4 })
        ));
        assert!(matches!(
            toolbar.scroll_padding(&ctx, egui::MouseWheelUnit::Page, 1.),
            Some(EditorCommand::SetExportPadding { pixels: 128 })
        ));
    }
    fn frame(
        ctx: &egui::Context,
        toolbar: &mut Toolbar,
        width: f32,
        mut events: Vec<egui::Event>,
    ) -> Vec<EditorCommand> {
        toolbar.route_panel_drag(ctx, &mut events);
        let scene = CanvasState {
            dim_amount: 0.,
            notice: None,
            regions: ctx.data_mut(|data| {
                data.get_temp::<Vec<cookie_cutter_core::CaptureRegion>>(egui::Id::new(
                    "test-regions",
                ))
                .unwrap_or_default()
            }),
            undimmed_regions: ctx.data_mut(|data| data.get_temp::<Vec<cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>>>(egui::Id::new("test-undimmed"))).unwrap_or_else(|| ctx.data_mut(|data| data.get_temp::<Vec<cookie_cutter_core::CaptureRegion>>(egui::Id::new("test-regions"))).unwrap_or_default().iter().map(|region| region.rect).collect()),
            padded_regions: vec![],
            export_scale_120: 120,
            objects: vec![],
            selected_regions: vec![],
            selected_objects: vec![],
            rotating_objects: false,
            editing_object: None,
            object_marquee: None,
        };
        let mut commands = vec![];
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 720.))),
                events,
                viewports: [(
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        native_pixels_per_point: Some(1.25),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            |ctx| {
                commands.clear();
                crate::test_geometry::begin_pass(ctx);
                toolbar.show(ctx, "HEADLESS-1", &scene, &mut commands);
            },
        );
        commands
    }
    fn rect(ctx: &egui::Context, label: &str) -> Rect {
        let r = ctx.data_mut(|d| {
            d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()[label]
        });
        Rect::from_min_max(Pos2::new(r[0], r[1]), Pos2::new(r[2], r[3]))
    }
    fn pointer(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }
    #[test]
    fn optional_tools_and_categories_disappear_and_single_tools_activate_directly() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.tool_config = cookie_cutter_core::Config::from_toml("[editor]\ndisabled_tools = ['qr','pencil','rectangle','ellipse','star','heart','polygon','diamond','hexagon','blur','pixelate','smart-censor','strong-blur','strong-pixelate','arrow','step','text','eraser']").unwrap().editor;
        for _ in 0..3 {
            frame(&ctx, &mut toolbar, 1280., vec![]);
        }
        let geometry = ctx.data_mut(|d| {
            d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        for present in ["Region", "Select", "Brush", "Triangle"] {
            assert!(geometry.contains_key(present), "{present}: {geometry:?}");
        }
        for absent in [
            "QR", "Pen", "Shapes", "Privacy", "Arrow", "Step", "Text", "Eraser", "Pencil",
        ] {
            assert!(!geometry.contains_key(absent), "{absent}: {geometry:?}");
        }
        let commands = click_widget(&ctx, &mut toolbar, "Brush", 1280.);
        assert!(commands.iter().any(|c| matches!(
            c,
            EditorCommand::ActivateTool {
                tool: ToolKind::Brush
            }
        )));
        let commands = click_widget(&ctx, &mut toolbar, "Triangle", 1280.);
        assert!(commands.iter().any(|c| matches!(
            c,
            EditorCommand::ActivateTool {
                tool: ToolKind::Rectangle
            }
        )));
        assert_eq!(toolbar.defaults.rectangle.shape, ShapeKind::Triangle);
    }

    #[test]
    fn disabled_shortcuts_and_profiles_cannot_reactivate_hidden_tools() {
        let mut toolbar = toolbar();
        toolbar.tool_config = cookie_cutter_core::Config::from_toml(
            "[editor]\ndisabled_tools = ['qr','pencil','star']",
        )
        .unwrap()
        .editor;
        let mut commands = vec![];
        toolbar.activate_qr(&mut commands);
        toolbar.activate_shortcut(
            crate::shortcuts::ToolShortcut::Tool(ToolKind::Pencil),
            &mut commands,
        );
        toolbar.activate_shortcut(
            crate::shortcuts::ToolShortcut::Shape(ShapeKind::Star),
            &mut commands,
        );
        assert!(commands.is_empty());
        assert!(!toolbar.qr.borrow().active);
        assert_eq!(toolbar.tool, ToolKind::Region);
        toolbar.tool = ToolKind::Rectangle;
        let mut profile = toolbar.defaults.clone();
        profile.rectangle.shape = ShapeKind::Star;
        toolbar.apply_profile(1, &profile);
        assert_eq!(toolbar.tool, ToolKind::Region);
        assert!(
            toolbar
                .tool_config
                .disabled_tools
                .contains(&cookie_cutter_core::config::DisabledTool::Qr)
        );
    }

    #[test]
    fn temporary_select_restore_revalidates_the_current_profile_and_queued_commands() {
        let mut toolbar = toolbar();
        toolbar.tool_config.disabled_tools = vec![cookie_cutter_core::config::DisabledTool::Star];
        toolbar.tool = ToolKind::Pointer;
        let mut commands = vec![];
        toolbar.restore_tool(ToolKind::Rectangle, &mut commands);
        assert_eq!(toolbar.tool, ToolKind::Rectangle);
        let mut profile = toolbar.defaults.clone();
        profile.rectangle.shape = ShapeKind::Star;
        toolbar.apply_profile(1, &profile);
        toolbar.validate_tool_command(&mut commands[0]);
        assert!(matches!(
            commands[0],
            EditorCommand::RestoreTool {
                tool: ToolKind::Region
            }
        ));
        toolbar.tool = ToolKind::Pointer;
        commands.clear();
        toolbar.restore_tool(ToolKind::Rectangle, &mut commands);
        assert_eq!(toolbar.tool, ToolKind::Region);
        assert!(matches!(
            commands[0],
            EditorCommand::RestoreTool {
                tool: ToolKind::Region
            }
        ));
    }

    #[test]
    fn rapid_profile_keys_preserve_order_before_the_next_frame() {
        let mut toolbar = toolbar();
        let mut commands = Vec::new();
        toolbar.request_profile(1, &mut commands);
        toolbar.request_profile(0, &mut commands);
        toolbar.request_profile(0, &mut commands);
        let indices: Vec<_> = commands
            .iter()
            .filter_map(|c| match c {
                EditorCommand::SelectProfile { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        assert_eq!(indices, vec![1, 0]);
    }

    #[test]
    fn profiles_preserve_session_edits_and_reset_for_a_new_capture() {
        let mut first = toolbar();
        let mut second = toolbar(); // another output in the same capture
        let original = first.defaults.clone();
        first.defaults.pencil.width = 11.;
        second.defaults = first.defaults.clone();
        let switch = |first: &mut Toolbar, second: &mut Toolbar, index| {
            let mut commands = Vec::new();
            first.request_profile(index, &mut commands);
            let [
                EditorCommand::SelectProfile {
                    index,
                    tool_defaults,
                },
            ] = commands.as_slice()
            else {
                panic!("missing profile command")
            };
            first.apply_profile(*index, tool_defaults);
            second.apply_profile(*index, tool_defaults);
            assert_eq!(first.defaults, second.defaults);
            assert_eq!(first.profile, second.profile);
        };
        switch(&mut first, &mut second, 1);
        let blue = first.defaults.clone();
        first.defaults.pencil.width = 19.;
        second.defaults = first.defaults.clone();
        switch(&mut first, &mut second, 9);
        assert_ne!(first.defaults.pencil.color, blue.pencil.color);
        switch(&mut first, &mut second, 1);
        assert_eq!(first.defaults.pencil.width, 19.);
        switch(&mut first, &mut second, 0);
        assert_eq!(first.defaults.pencil.width, 11.);
        let mut fresh = toolbar();
        assert_eq!(fresh.defaults, original);
        let mut commands = Vec::new();
        fresh.request_profile(1, &mut commands);
        let EditorCommand::SelectProfile { tool_defaults, .. } = &commands[0] else {
            panic!()
        };
        assert_eq!(**tool_defaults, blue);
        commands.clear();
        fresh.request_profile(0, &mut commands);
        fresh.request_profile(10, &mut commands);
        assert!(commands.is_empty());
    }

    #[test]
    fn font_search_filters_and_confirms_with_down_then_enter() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.tool = ToolKind::Text;
        frame(&ctx, &mut toolbar, 1280., vec![]);
        click_widget(&ctx, &mut toolbar, "Font family", 1280.);
        frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![egui::Event::Text("serif".into())],
        );
        let expected = crate::tool_parameters::font_families()
            .iter()
            .filter(|name| name.to_lowercase().contains("serif"))
            .nth(1)
            .unwrap()
            .clone();
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let commands = frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![key(egui::Key::ArrowDown), key(egui::Key::Enter)],
        );
        assert_eq!(toolbar.defaults.text.font_family, expected);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, EditorCommand::UpdateToolDefaults { .. }))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, EditorCommand::Finalize { .. }))
        );
    }
    #[test]
    fn font_results_survive_anchor_release_and_cover_active_text_editor() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.tool = ToolKind::Text;
        toolbar.text_active = true;
        toolbar.text = "0 -> 1 hello world".into();
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(rect(&ctx, "Font family").height() >= 28.);
        click_widget(&ctx, &mut toolbar, "Font family", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let name = crate::tool_parameters::font_families()
            .iter()
            .find(|name| {
                name.to_lowercase()
                    .contains(&toolbar.defaults.text.font_family.to_lowercase())
            })
            .unwrap()
            .clone();
        let result = rect(&ctx, &format!("Font result: {name}"));
        let layer = ctx.layer_id_at(result.center()).unwrap();
        assert_ne!(layer.id, egui::Id::new("toolbar"));
        click_widget(&ctx, &mut toolbar, &format!("Font result: {name}"), 1280.);
        assert_eq!(toolbar.defaults.text.font_family, name);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(!egui::Popup::is_any_open(&ctx));
        click_widget(&ctx, &mut toolbar, "Font family", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(egui::Popup::is_any_open(&ctx));
        let outside = Pos2::new(1200., 680.);
        frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![egui::Event::PointerMoved(outside), pointer(outside, true)],
        );
        frame(&ctx, &mut toolbar, 1280., vec![pointer(outside, false)]);
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn privacy_labels_fit_a_compact_fixed_width_tile() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        let mut widths = vec![];
        for (tool, label) in [
            (ToolKind::Region, "Privacy"),
            (ToolKind::StrongBlur, "Strong blur"),
            (ToolKind::StrongPixelate, "Strong pixelate"),
        ] {
            toolbar.tool = tool;
            frame(&ctx, &mut toolbar, 1280., vec![]);
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let button = rect(&ctx, label);
            assert!(button.contains_rect(rect(&ctx, &format!("{label} label"))));
            assert!(button.width() < 105.);
            widths.push(button.width());
        }
        assert!(widths.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn arrow_rows_are_separate_and_opening_them_does_not_edit_defaults() {
        for width in [1280., 640.] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.tool = ToolKind::Arrow;
            let original = toolbar.defaults.clone();
            frame(&ctx, &mut toolbar, width, vec![]);
            let commands = frame(&ctx, &mut toolbar, width, vec![]);
            assert!(commands.is_empty());
            assert_eq!(toolbar.defaults, original);
            let start = rect(&ctx, "Arrow Start row");
            let end = rect(&ctx, "Arrow End row");
            assert!(end.top() > start.bottom());
            for (row, name) in [(start, "Start"), (end, "End")] {
                for field in ["stroke", "color", "head size"] {
                    assert!(row.contains_rect(rect(&ctx, &format!("{name} {field}"))));
                }
            }
        }
    }

    #[test]
    fn shape_shortcuts_publish_defaults_before_activation_and_preserve_style() {
        let mut toolbar = toolbar();
        toolbar.defaults.rectangle.stroke_opacity = 0.45;
        let original = toolbar.defaults.clone();
        for (key, modifiers, shape) in [
            ('S', egui::Modifiers::SHIFT, ShapeKind::Star),
            ('H', egui::Modifiers::SHIFT, ShapeKind::Heart),
            ('N', egui::Modifiers::NONE, ShapeKind::Polygon),
            ('T', egui::Modifiers::SHIFT, ShapeKind::Triangle),
            ('D', egui::Modifiers::NONE, ShapeKind::Diamond),
            ('G', egui::Modifiers::NONE, ShapeKind::Hexagon),
            ('U', egui::Modifiers::NONE, ShapeKind::Rectangle),
        ] {
            let action = toolbar
                .resolve_shortcut(key as u32, modifiers, false)
                .unwrap();
            let shortcut = crate::shortcuts::tool(action).unwrap();
            let mut commands = vec![];
            toolbar.activate_shortcut(shortcut, &mut commands);
            let mut expected = original.clone();
            expected.rectangle.shape = shape;
            assert_eq!(toolbar.defaults, expected);
            assert_eq!(toolbar.tool, ToolKind::Rectangle);
            assert!(matches!(commands.as_slice(), [
                EditorCommand::UpdateToolDefaults { tool_defaults },
                EditorCommand::ActivateTool { tool: ToolKind::Rectangle },
            ] if **tool_defaults == expected));
            commands.clear();
            toolbar.activate_shortcut(shortcut, &mut commands);
            assert!(matches!(
                commands.as_slice(),
                [EditorCommand::ActivateTool {
                    tool: ToolKind::Rectangle
                },]
            ));
        }
    }

    #[test]
    fn shape_popup_keeps_foreground_layer_on_its_closing_frame() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        frame(&ctx, &mut toolbar, 1280., vec![]);
        click_widget(&ctx, &mut toolbar, "Shapes", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let pos = rect(&ctx, "Heart").center();
        frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![egui::Event::PointerMoved(pos), pointer(pos, true)],
        );
        frame(&ctx, &mut toolbar, 1280., vec![pointer(pos, false)]);
        assert_eq!(ctx.layer_id_at(pos).unwrap().order, egui::Order::Foreground);
        assert!(!egui::Popup::is_any_open(&ctx));
        frame(&ctx, &mut toolbar, 1280., vec![]);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert_ne!(
            ctx.layer_id_at(pos).map(|l| l.order),
            Some(egui::Order::Foreground)
        );
    }

    #[test]
    fn separate_region_menus_follow_overlap_groups_and_emit_batch_actions() {
        use cookie_cutter_core::{CaptureRegion, Rect as CoreRect};
        use cookie_cutter_editor_protocol::EditorAction;
        for (title, label, action) in [
            ("Save", "Save regions separately", EditorAction::SaveRegions),
            ("Pin", "Pin regions separately", EditorAction::PinRegions),
            (
                "Send to Pantry",
                "Send regions separately to Pantry",
                EditorAction::SendRegionsToPantry,
            ),
        ] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.pantry_enabled = true;
            let regions = [0., 100.]
                .map(|x| {
                    CaptureRegion::new(CoreRect::from_xywh(x, 200., 50., 50.).unwrap()).unwrap()
                })
                .to_vec();
            ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-regions"), regions));
            frame(&ctx, &mut toolbar, 1280., vec![]);
            click_widget(&ctx, &mut toolbar, &format!("{title} menu"), 1280.);
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let commands = click_widget(&ctx, &mut toolbar, label, 1280.);
            assert!(
                matches!(commands.as_slice(), [EditorCommand::Finalize { action: actual, save_path: None }] if *actual == action),
                "{title}: {commands:?}"
            );

            // A transitive overlap chain is one image and exposes no batch entry.
            let regions = [0., 30., 60.]
                .map(|x| {
                    CaptureRegion::new(CoreRect::from_xywh(x, 200., 50., 50.).unwrap()).unwrap()
                })
                .to_vec();
            ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-regions"), regions));
            frame(&ctx, &mut toolbar, 1280., vec![]);
            if title == "Save" {
                click_widget(&ctx, &mut toolbar, "Save menu", 1280.);
                frame(&ctx, &mut toolbar, 1280., vec![]);
            }
            let geometry = ctx.data_mut(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            });
            assert!(!geometry.contains_key(label));
            if title != "Save" {
                assert!(!geometry.contains_key(&format!("{title} menu")));
            }
        }
    }

    #[test]
    fn adjacent_region_menus_switch_to_the_clicked_destination() {
        use cookie_cutter_core::{CaptureRegion, Rect as CoreRect};
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.pantry_enabled = true;
        let regions = [0., 100.]
            .map(|x| CaptureRegion::new(CoreRect::from_xywh(x, 300., 50., 50.).unwrap()).unwrap())
            .to_vec();
        ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-regions"), regions));
        frame(&ctx, &mut toolbar, 1280., vec![]);
        click_widget(&ctx, &mut toolbar, "Save menu", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        click_widget(&ctx, &mut toolbar, "Pin menu", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let geometry = ctx.data_mut(|data| {
            data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        assert!(
            geometry.contains_key("Pin regions separately"),
            "{geometry:?}"
        );
        assert!(!geometry.contains_key("Save regions separately"));
    }

    #[test]
    fn implicit_multi_output_selection_does_not_expose_separate_region_actions() {
        use cookie_cutter_core::Rect as CoreRect;
        for selected in [false, true] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.pantry_enabled = true;
            let effective: Vec<cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>> =
                if selected {
                    vec![
                        CoreRect::from_xywh(0., 0., 1280., 720.).unwrap(),
                        CoreRect::from_xywh(1280., 0., 1280., 720.).unwrap(),
                    ]
                } else {
                    vec![]
                };
            ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-undimmed"), effective));
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let geometry = ctx.data_mut(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            });
            for title in ["Pin menu", "Send to Pantry menu"] {
                assert!(
                    !geometry.contains_key(title),
                    "{title}, default selection={selected}"
                );
            }
            click_widget(&ctx, &mut toolbar, "Save menu", 1280.);
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let geometry = ctx.data_mut(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            });
            assert!(!geometry.contains_key("Save regions separately"));
        }
    }

    #[test]
    fn disabled_separate_region_actions_hide_choices_for_disjoint_regions() {
        use cookie_cutter_core::{CaptureRegion, Rect as CoreRect};
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.pantry_enabled = true;
        toolbar.tool_config.separate_region_actions = false;
        let regions = [0., 100.]
            .map(|x| CaptureRegion::new(CoreRect::from_xywh(x, 300., 50., 50.).unwrap()).unwrap())
            .to_vec();
        ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-regions"), regions));
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let geometry = ctx.data_mut(|data| {
            data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        for title in ["Pin menu", "Send to Pantry menu"] {
            assert!(!geometry.contains_key(title));
        }
        click_widget(&ctx, &mut toolbar, "Save menu", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let geometry = ctx.data_mut(|data| {
            data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                "test-geometry",
            ))
            .unwrap()
        });
        assert!(geometry.contains_key("Save as..."));
        assert!(!geometry.contains_key("Save regions separately"));
    }

    #[test]
    fn actual_action_buttons_emit_one_command() {
        for (label, action) in [
            ("Copy", cookie_cutter_editor_protocol::EditorAction::Copy),
            ("Save", cookie_cutter_editor_protocol::EditorAction::Save),
            ("Pin", cookie_cutter_editor_protocol::EditorAction::Pin),
            (
                "Send to Pantry",
                cookie_cutter_editor_protocol::EditorAction::SendToPantry,
            ),
        ] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.pantry_enabled = true;
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let pos = rect(&ctx, label).center();
            assert!(
                frame(
                    &ctx,
                    &mut toolbar,
                    1280.,
                    vec![egui::Event::PointerMoved(pos), pointer(pos, true)]
                )
                .is_empty()
            );
            let commands = frame(&ctx, &mut toolbar, 1280., vec![pointer(pos, false)]);
            assert!(
                matches!(commands.as_slice(), [EditorCommand::Finalize { action: actual, save_path: None }] if *actual == action),
                "{label}: {commands:?}"
            );
        }
    }
    #[test]
    fn action_visibility_preserves_save_as_access_without_empty_menus() {
        for mask in 0..16 {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.tool_config.show_copy = mask & 1 != 0;
            toolbar.tool_config.show_save = mask & 2 != 0;
            toolbar.tool_config.show_save_as = mask & 4 != 0;
            toolbar.tool_config.show_pin = mask & 8 != 0;
            for _ in 0..2 {
                frame(&ctx, &mut toolbar, 1280., vec![]);
            }
            let geometry = ctx.data_mut(|d| {
                d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            });
            for (label, visible) in [
                ("Copy", mask & 1 != 0),
                ("Save", mask & 2 != 0),
                ("Save menu", mask & 6 == 6),
                ("Save as...", mask & 6 == 4),
                ("Pin", mask & 8 != 0),
                ("Send to Pantry", false),
                ("Close", true),
            ] {
                assert_eq!(geometry.contains_key(label), visible, "{mask}: {label}");
            }
        }
    }
    #[test]
    fn standalone_save_as_opens_a_dialog_without_finalizing() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.tool_config.show_save = false;
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(click_widget(&ctx, &mut toolbar, "Save as...", 1280.).is_empty());
        assert!(toolbar.has_dialog());
    }
    #[test]
    fn hidden_save_as_shortcut_opens_dialog_while_text_has_focus() {
        for keysym in [Keysym::s, Keysym::S] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.tool_config.show_copy = false;
            toolbar.tool_config.show_save = false;
            toolbar.tool_config.show_save_as = false;
            toolbar.tool_config.show_pin = false;
            toolbar.text_control(true, "annotation", 10);
            frame(&ctx, &mut toolbar, 1280., vec![]);
            ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("annotation-text")));
            assert!(ctx.wants_keyboard_input());
            let mut commands = vec![];
            assert!(press_shortcut(
                &mut toolbar,
                keysym,
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    shift: true,
                    ..egui::Modifiers::NONE
                },
                &mut commands,
            ));
            assert!(toolbar.has_dialog());
            assert!(commands.is_empty(), "{commands:?}");
            assert!(ctx.wants_keyboard_input());
        }
    }
    #[test]
    fn hidden_save_and_pin_keep_shortcuts_and_imported_save_opens_dialog() {
        for (keysym, action) in [
            (Keysym::s, cookie_cutter_editor_protocol::EditorAction::Save),
            (Keysym::S, cookie_cutter_editor_protocol::EditorAction::Save),
            (Keysym::p, cookie_cutter_editor_protocol::EditorAction::Pin),
            (Keysym::P, cookie_cutter_editor_protocol::EditorAction::Pin),
        ] {
            let mut toolbar = toolbar();
            toolbar.tool_config.show_save = false;
            toolbar.tool_config.show_save_as = false;
            toolbar.tool_config.show_pin = false;
            let mut commands = vec![];
            assert!(press_shortcut(
                &mut toolbar,
                keysym,
                egui::Modifiers::CTRL,
                &mut commands
            ));
            assert!(
                matches!(commands.as_slice(), [EditorCommand::Finalize { action: actual, save_path: None }] if *actual == action),
                "{commands:?}"
            );
            assert!(!toolbar.has_dialog());
        }
        let mut toolbar = toolbar();
        toolbar.tool_config.show_save = false;
        toolbar.tool_config.show_save_as = false;
        toolbar.save_as = true;
        let mut commands = vec![];
        assert!(press_shortcut(
            &mut toolbar,
            Keysym::s,
            egui::Modifiers::CTRL,
            &mut commands
        ));
        assert!(toolbar.has_dialog());
        assert!(commands.is_empty());
        assert!(!press_shortcut(
            &mut toolbar,
            Keysym::p,
            egui::Modifiers::CTRL,
            &mut commands
        ));
        assert!(commands.is_empty());
        toolbar.cancel_dialog();
        for modifiers in [
            egui::Modifiers::SHIFT,
            egui::Modifiers {
                ctrl: true,
                alt: true,
                shift: true,
                ..egui::Modifiers::NONE
            },
        ] {
            assert!(!matches!(
                toolbar.resolve_shortcut(Keysym::S.raw(), modifiers, false),
                Some(ShortcutAction::Save | ShortcutAction::SaveAs | ShortcutAction::Pin)
            ));
            assert!(!toolbar.has_dialog());
            assert!(commands.is_empty());
        }
    }

    #[test]
    fn hidden_actions_follow_rebound_chords_and_unbound_actions_stay_available_by_button() {
        let mut toolbar = toolbar();
        toolbar.tool_config.show_save = false;
        toolbar.tool_config.show_save_as = false;
        toolbar.tool_config.show_pin = false;
        toolbar
            .tool_config
            .shortcuts
            .set(ShortcutAction::Save, vec!["F5".parse().unwrap()]);
        toolbar
            .tool_config
            .shortcuts
            .set(ShortcutAction::SaveAs, vec!["F6".parse().unwrap()]);
        toolbar
            .tool_config
            .shortcuts
            .set(ShortcutAction::Pin, vec![]);
        let mut commands = vec![];
        assert!(!press_shortcut(
            &mut toolbar,
            Keysym::s,
            egui::Modifiers::CTRL,
            &mut commands
        ));
        assert!(!press_shortcut(
            &mut toolbar,
            Keysym::p,
            egui::Modifiers::CTRL,
            &mut commands
        ));
        assert!(press_shortcut(
            &mut toolbar,
            Keysym::F5,
            egui::Modifiers::NONE,
            &mut commands
        ));
        assert!(matches!(
            commands.as_slice(),
            [EditorCommand::Finalize {
                action: cookie_cutter_editor_protocol::EditorAction::Save,
                ..
            }]
        ));
        commands.clear();
        assert!(press_shortcut(
            &mut toolbar,
            Keysym::F6,
            egui::Modifiers::NONE,
            &mut commands
        ));
        assert!(toolbar.has_dialog());
        assert!(commands.is_empty());

        let ctx = crate::ui_fonts::context();
        toolbar.cancel_dialog();
        toolbar.tool_config.show_pin = true;
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(matches!(
            click_widget(&ctx, &mut toolbar, "Pin", 1280.).as_slice(),
            [EditorCommand::Finalize {
                action: cookie_cutter_editor_protocol::EditorAction::Pin,
                ..
            }]
        ));
    }

    #[test]
    fn history_buttons_invoke_actions_after_the_keyboard_binding_is_changed_or_cleared() {
        for (label, action, bindings) in [
            ("Undo", ShortcutAction::Undo, vec![]),
            ("Redo", ShortcutAction::Redo, vec!["F8".parse().unwrap()]),
        ] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            toolbar.tool_config.shortcuts.set(action, bindings);
            frame(&ctx, &mut toolbar, 1280., vec![]);
            let commands = click_widget(&ctx, &mut toolbar, label, 1280.);
            assert!(
                matches!(commands.as_slice(), [EditorCommand::InvokeShortcut { action: actual }] if *actual == action),
                "{label}: {commands:?}"
            );
        }
    }

    #[test]
    fn keyboard_document_actions_emit_semantic_commands() {
        let mut toolbar = toolbar();
        for (key, modifiers, action) in [
            (Keysym::z, egui::Modifiers::CTRL, ShortcutAction::Undo),
            (Keysym::d, egui::Modifiers::CTRL, ShortcutAction::Duplicate),
            (
                Keysym::Left,
                egui::Modifiers::SHIFT,
                ShortcutAction::MoveLeftFast,
            ),
        ] {
            let mut commands = vec![];
            assert!(press_shortcut(&mut toolbar, key, modifiers, &mut commands));
            assert!(
                matches!(commands.as_slice(), [EditorCommand::InvokeShortcut { action: actual }] if *actual == action)
            );
        }
    }
    #[test]
    fn text_edits_precede_ribbon_finalization_in_the_same_frame() {
        let ctx = crate::ui_fonts::context();
        // Retain text focus so the frame exercises both commands together.
        ctx.options_mut(|options| {
            options.input_options.surrender_focus_on = egui::SurrenderFocusOn::Never;
        });
        let mut toolbar = toolbar();
        toolbar.text_control(true, "prior", 5);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let pos = rect(&ctx, "Save").center();
        frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![egui::Event::PointerMoved(pos), pointer(pos, true)],
        );
        // A text-editor control update and input can arrive before the same
        // frame that receives the action button's release.
        toolbar.text_control(true, "fresh ", 6);
        let commands = frame(
            &ctx,
            &mut toolbar,
            1280.,
            vec![egui::Event::Text("text".into()), pointer(pos, false)],
        );
        assert!(
            matches!(commands.first(), Some(EditorCommand::TextEdited { text, .. }) if text == "fresh text"),
            "{commands:?}"
        );
        assert!(matches!(
            commands.last(),
            Some(EditorCommand::Finalize {
                action: cookie_cutter_editor_protocol::EditorAction::Save,
                save_path: None,
            })
        ));
    }
    #[test]
    fn padding_slider_snaps_during_drag_and_emits_shared_export_setting() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let padding = rect(&ctx, "Padding");
        let undo = rect(&ctx, "Undo");
        assert!(padding.right() < undo.left());
        assert!((rect(&ctx, "Padding control").center().y - undo.center().y).abs() < 1.);
        let start = Pos2::new(padding.left() + 1., padding.center().y);
        assert!(
            frame(
                &ctx,
                &mut toolbar,
                1280.,
                vec![egui::Event::PointerMoved(start), pointer(start, true)],
            )
            .is_empty()
        );
        let mut changes = vec![];
        for step in (0..=100).chain((0..100).rev()) {
            let pos = Pos2::new(
                egui::lerp(
                    (padding.left() + 1.)..=(padding.right() - 1.),
                    step as f32 / 100.,
                ),
                padding.center().y,
            );
            let before = toolbar.export_padding_pixels;
            let commands = frame(
                &ctx,
                &mut toolbar,
                1280.,
                vec![egui::Event::PointerMoved(pos)],
            );
            assert!(matches!(
                toolbar.export_padding_pixels,
                0 | 4 | 8 | 16 | 32 | 48 | 64 | 128
            ));
            if toolbar.export_padding_pixels == before {
                assert!(commands.is_empty(), "unchanged padding: {commands:?}");
            } else {
                assert!(
                    matches!(commands.as_slice(), [EditorCommand::SetExportPadding { pixels }]
                    if *pixels == toolbar.export_padding_pixels)
                );
                changes.push(toolbar.export_padding_pixels);
            }
        }
        assert_eq!(
            changes,
            [4, 8, 16, 32, 48, 64, 128, 64, 48, 32, 16, 8, 4, 0]
        );
        assert!(frame(&ctx, &mut toolbar, 1280., vec![pointer(start, false)]).is_empty());
    }
    #[test]
    fn padding_and_history_do_not_overlap_on_narrow_toolbars() {
        for width in [1440., 1280., 948., 900., 640., 520., 360.] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            frame(&ctx, &mut toolbar, width, vec![]);
            let padding = rect(&ctx, "Padding control");
            let undo = rect(&ctx, "Undo");
            assert!(
                padding.right() < undo.left() || padding.bottom() <= undo.top(),
                "padding overlaps Undo at {width}px"
            );
            assert!(padding.left() >= 0. && padding.right() <= width);
        }
    }
    fn click_widget(
        ctx: &egui::Context,
        toolbar: &mut Toolbar,
        label: &str,
        width: f32,
    ) -> Vec<EditorCommand> {
        let pos = rect(ctx, label).center();
        frame(
            ctx,
            toolbar,
            width,
            vec![egui::Event::PointerMoved(pos), pointer(pos, true)],
        );
        frame(ctx, toolbar, width, vec![pointer(pos, false)])
    }
    #[test]
    fn save_as_button_opens_a_dialog_without_finalizing() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(click_widget(&ctx, &mut toolbar, "Save menu", 1280.).is_empty());
        frame(&ctx, &mut toolbar, 1280., vec![]);
        assert!(click_widget(&ctx, &mut toolbar, "Save as...", 1280.).is_empty());
        assert!(toolbar.has_dialog());
        assert!(toolbar.cancel_dialog());
        assert!(!toolbar.has_dialog());
    }
    #[test]
    fn grouped_menus_activate_every_tool_and_close_after_selection() {
        for (group, tools) in [
            (
                "Pen",
                vec![("Pencil", ToolKind::Pencil), ("Brush", ToolKind::Brush)],
            ),
            (
                "Shapes",
                vec![
                    ("Rectangle", ToolKind::Rectangle),
                    ("Ellipse", ToolKind::Ellipse),
                ],
            ),
            (
                "Privacy",
                vec![
                    ("Blur", ToolKind::Blur),
                    ("Pixelate", ToolKind::Pixelate),
                    ("Censor", ToolKind::SmartCensor),
                    ("Strong blur", ToolKind::StrongBlur),
                    ("Strong pixelate", ToolKind::StrongPixelate),
                ],
            ),
            (
                "Highlights",
                vec![
                    ("Highlight", ToolKind::Highlight),
                    ("Blur highlight", ToolKind::BlurHighlight),
                ],
            ),
        ] {
            for (label, tool) in tools {
                let ctx = crate::ui_fonts::context();
                let mut toolbar = toolbar();
                frame(&ctx, &mut toolbar, 640., vec![]);
                toolbar.qr.borrow_mut().activate();
                frame(&ctx, &mut toolbar, 640., vec![]);
                let group_width = rect(&ctx, group).width();
                assert!(click_widget(&ctx, &mut toolbar, group, 640.).is_empty());
                frame(&ctx, &mut toolbar, 640., vec![]);
                let commands = click_widget(&ctx, &mut toolbar, label, 640.);
                assert!(
                    matches!(commands.as_slice(), [EditorCommand::ActivateTool { tool: actual }] if *actual == tool),
                    "{group}/{label}: {commands:?}"
                );
                assert_eq!(toolbar.tool, tool);
                assert!(
                    !toolbar.qr.borrow().active,
                    "QR retained ownership after {label}"
                );
                frame(&ctx, &mut toolbar, 640., vec![]);
                assert!(!egui::Popup::is_any_open(&ctx));
                // The menu tile now names (and paints the icon for) its active
                // child, then returns to the category when another tool wins.
                assert_eq!(rect(&ctx, label).width(), group_width);
                click_widget(&ctx, &mut toolbar, "Region", 640.);
                frame(&ctx, &mut toolbar, 640., vec![]);
                rect(&ctx, group);
            }
        }
    }
    #[test]
    fn actions_are_compact_and_each_wrapped_row_ends_at_the_right_edge() {
        for width in [1920., 1366., 1280., 1024., 640., 360.] {
            for pantry in [false, true] {
                for mask in 0..16 {
                    let ctx = crate::ui_fonts::context();
                    let mut toolbar = toolbar();
                    toolbar.pantry_enabled = pantry;
                    toolbar.tool_config.show_copy = mask & 1 != 0;
                    toolbar.tool_config.show_save = mask & 2 != 0;
                    toolbar.tool_config.show_save_as = mask & 4 != 0;
                    toolbar.tool_config.show_pin = mask & 8 != 0;
                    for _ in 0..3 {
                        frame(&ctx, &mut toolbar, width, vec![]);
                    }
                    let panel =
                        ctx.memory(|memory| memory.area_rect(egui::Id::new("toolbar")).unwrap());
                    let geometry = ctx.data_mut(|data| {
                        data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(
                            egui::Id::new("test-geometry"),
                        )
                        .unwrap()
                    });
                    let mut rows = std::collections::BTreeMap::<i32, f32>::new();
                    for label in [
                        "Copy",
                        "Save",
                        "Save menu",
                        "Save as...",
                        "Pin",
                        "Send to Pantry",
                        "Close",
                    ] {
                        let Some(r) = geometry.get(label) else {
                            continue;
                        };
                        assert!(
                            r[0] >= panel.left() && r[2] <= panel.right(),
                            "{width}, {pantry}, {mask}: {label} {r:?}, panel {panel:?}"
                        );
                        rows.entry(((r[1] + r[3]) / 2.).round() as i32)
                            .and_modify(|right| *right = right.max(r[2]))
                            .or_insert(r[2]);
                        if matches!(label, "Copy" | "Send to Pantry") {
                            assert!(r[2] - r[0] < 64., "{label} is too wide: {r:?}");
                        }
                    }
                    for right in rows.values() {
                        assert!(
                            (panel.right() - 10. - right).abs() < 1.5,
                            "{width}, {pantry}, {mask}: action right {right}, panel {panel:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn full_width_ribbon_keeps_actions_on_the_tool_row() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        toolbar.pantry_enabled = true;
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let row = rect(&ctx, "Region");
        assert!(
            rect(&ctx, "Undo").top() < row.bottom() + 80.,
            "Region {row:?}; Undo {:?}; Copy {:?}; Highlights {:?}; Close {:?}",
            rect(&ctx, "Undo"),
            rect(&ctx, "Copy"),
            rect(&ctx, "Highlights"),
            rect(&ctx, "Close")
        );
        assert!(rect(&ctx, "Redo").left() > 1000.);
        for label in [
            "Select",
            "Pen",
            "Shapes",
            "Arrow",
            "Step",
            "Text",
            "Privacy",
            "Eraser",
            "Copy",
            "Save",
            "Save menu",
            "QR",
            "Pin",
            "Send to Pantry",
            "Close",
        ] {
            assert!(
                (rect(&ctx, label).top() - row.top()).abs() < 1.,
                "{label} wrapped unexpectedly: {:?} vs {:?}",
                rect(&ctx, label),
                row
            );
        }
    }
    #[test]
    fn panel_drags_over_controls_without_activating_them() {
        for (button, modifiers) in [
            (egui::PointerButton::Primary, egui::Modifiers::ALT),
            (egui::PointerButton::Secondary, egui::Modifiers::NONE),
        ] {
            for label in ["Close", "Padding"] {
                let ctx = crate::ui_fonts::context();
                let mut toolbar = toolbar();
                frame(&ctx, &mut toolbar, 1920., vec![]);
                let start = rect(&ctx, label).center();
                let end = start + Vec2::new(-80., 160.);
                let press = egui::Event::PointerButton {
                    pos: start,
                    button,
                    pressed: true,
                    modifiers,
                };
                let release = egui::Event::PointerButton {
                    pos: end,
                    button,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                };
                for events in [
                    vec![egui::Event::PointerMoved(start), press],
                    vec![egui::Event::PointerMoved(end)],
                    vec![release],
                    vec![egui::Event::PointerMoved(start)],
                ] {
                    let commands = frame(&ctx, &mut toolbar, 1920., events);
                    assert!(commands.is_empty(), "{button:?} on {label}: {commands:?}");
                }
                assert!(
                    rect(&ctx, label).center().distance(end) < 2.,
                    "{button:?} on {label}"
                );
                assert_eq!(toolbar.export_padding_pixels, 0);
            }
        }
    }

    #[test]
    fn panel_drag_respects_the_press_layer_and_pointer_leave() {
        let ctx = crate::ui_fonts::context();
        let mut toolbar = toolbar();
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let press = |pos| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        let control = rect(&ctx, "Close").center();
        let mut events = vec![
            press(Pos2::new(300., 600.)),
            egui::Event::PointerMoved(control),
        ];
        let canvas_events = events.clone();
        toolbar.route_panel_drag(&ctx, &mut events);
        assert_eq!(events, canvas_events);
        assert!(!toolbar.dragging_panel());

        let mut events = vec![press(control), egui::Event::PointerGone];
        toolbar.route_panel_drag(&ctx, &mut events);
        assert_eq!(events, [egui::Event::PointerGone]);
        assert!(!toolbar.dragging_panel());

        click_widget(&ctx, &mut toolbar, "Shapes", 1280.);
        frame(&ctx, &mut toolbar, 1280., vec![]);
        let menu_item = rect(&ctx, "Heart").center();
        let mut events = vec![press(menu_item)];
        toolbar.route_panel_drag(&ctx, &mut events);
        assert_eq!(events, [press(menu_item)]);
    }

    #[test]
    fn panel_starts_centered_wraps_and_stays_dragged() {
        for width in [1280., 640., 360.] {
            let ctx = crate::ui_fonts::context();
            let mut toolbar = toolbar();
            frame(&ctx, &mut toolbar, width, vec![]);
            frame(&ctx, &mut toolbar, width, vec![]);
            let panel = ctx.memory(|m| m.area_rect(egui::Id::new("toolbar")).unwrap());
            assert!(
                (panel.center().x - width / 2.).abs() < 2.,
                "{width}: {panel:?}"
            );
            assert!((panel.top() - 12.).abs() < 2., "{panel:?}");
            assert!(panel.left() >= 0. && panel.right() <= width, "{panel:?}");
            // An unmodified left drag on the border must not move the panel.
            let border = Pos2::new(panel.center().x, panel.top() + 2.);
            frame(
                &ctx,
                &mut toolbar,
                width,
                vec![egui::Event::PointerMoved(border), pointer(border, true)],
            );
            let border_end = border + Vec2::new(0., 50.);
            frame(
                &ctx,
                &mut toolbar,
                width,
                vec![egui::Event::PointerMoved(border_end)],
            );
            frame(&ctx, &mut toolbar, width, vec![pointer(border_end, false)]);
            assert_eq!(
                ctx.memory(|m| m.area_rect(egui::Id::new("toolbar")).unwrap()),
                panel
            );
            let pos = rect(&ctx, "Drag panel").center();
            frame(
                &ctx,
                &mut toolbar,
                width,
                vec![egui::Event::PointerMoved(pos), pointer(pos, true)],
            );
            let end = pos + Vec2::new(0., 120.);
            frame(
                &ctx,
                &mut toolbar,
                width,
                vec![egui::Event::PointerMoved(end)],
            );
            frame(&ctx, &mut toolbar, width, vec![pointer(end, false)]);
            frame(&ctx, &mut toolbar, width, vec![]);
            let dragged = ctx.memory(|m| m.area_rect(egui::Id::new("toolbar")).unwrap());
            assert!(
                (dragged.top() - panel.top() - 120.).abs() < 2.,
                "{panel:?} -> {dragged:?}"
            );
        }
    }
}
