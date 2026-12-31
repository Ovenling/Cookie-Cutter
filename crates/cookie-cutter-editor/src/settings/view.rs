//! Settings workspace with a category sidebar, tool list, forms and live preview.
use super::{
    fields,
    model::{Saved, Settings},
    preview::Preview,
};
#[cfg(test)]
use egui::Color32;
use egui::{Pos2, Rect, Vec2};
use std::sync::mpsc;
use toml::Value;

use super::{
    chrome::{self, ACCENT, CATEGORIES},
    history::History,
};

pub struct View {
    appearance: ovenling_ui::Appearance,
    settings: Option<Settings>,
    history: History,
    pub(super) server_frame: bool,
    brand: Option<egui::TextureHandle>,
    scroll: f32,
    feedback: Option<ovenling_ui::Severity>,
    category: &'static str,
    tool: usize,
    expanded: [bool; 3],
    profile: u8,
    validation: Option<String>,
    validation_dialog: Option<String>,
    worker: Option<mpsc::Receiver<Result<Saved, String>>>,
    preview: Preview,
    shortcuts: super::shortcuts::Page,
    about: bool,
    close_prompt: bool,
    close_after_save: bool,
    pub notice: String,
    pub exit: bool,
}
fn scroll_section(ui: &mut egui::Ui, inset: i8, contents: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new().inner_margin(inset).show(ui, contents);
        });
}

pub(super) fn changed(ui: &egui::Ui, key: &str, category: bool) -> bool {
    ui.data(|d| d.get_temp::<std::sync::Arc<Vec<String>>>(egui::Id::new("dirty-settings")))
        .is_some_and(|paths| {
            paths.iter().any(|p| {
                if category {
                    let page = if p.starts_with("global_shortcuts.")
                        || p.starts_with("editor.shortcuts.")
                    {
                        "shortcuts"
                    } else if p.starts_with("profiles.") || p == "editor.step_counter_start" {
                        "tools"
                    } else {
                        p.split('.').next().unwrap_or_default()
                    };
                    key == page
                } else {
                    p == key
                }
            })
        })
}
impl View {
    fn restore_page(&mut self, page: &str) {
        let mut parts = page.split('.');
        let section = parts.next().unwrap_or_default();
        if let Some(&(category, _)) = CATEGORIES.iter().find(|(name, _)| *name == section) {
            self.category = category;
            if category == "tools"
                && let Some(tool) = parts.next()
                && let Some(index) = fields::TOOLS.iter().position(|(key, _)| *key == tool)
            {
                self.tool = index;
            }
        }
    }

    pub fn new() -> Self {
        Self::from_result(Settings::load())
    }
    fn from_result(result: Result<Settings, String>) -> Self {
        let (settings, notice) = match result {
            Ok(settings) => (Some(settings), String::new()),
            Err(error) => (None, error),
        };
        Self {
            settings,
            appearance: Default::default(),
            history: History::default(),
            server_frame: false,
            brand: None,
            scroll: 0.,
            feedback: None,
            category: CATEGORIES[0].0,
            tool: fields::TOOLS
                .iter()
                .position(|(tool, _)| *tool == "text")
                .unwrap_or(0),
            expanded: [true; 3],
            profile: 0,
            validation: None,
            validation_dialog: None,
            worker: None,
            preview: Preview::default(),
            shortcuts: super::shortcuts::Page::default(),
            about: std::env::var_os("OVENLING_SHOW_ABOUT").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            close_prompt: false,
            close_after_save: false,
            notice,
            exit: false,
        }
    }
    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }
    pub fn request_close(&mut self) {
        self.about = false;
        self.shortcuts.cancel();
        self.validation_dialog = None;
        if self.busy() || self.settings.as_ref().is_some_and(Settings::dirty) {
            self.close_prompt = true;
        } else {
            self.exit = true;
        }
    }
    pub fn poll(&mut self) -> bool {
        let result = match self.worker.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("Saving stopped unexpectedly. Your edits are still available.".into())
            }
            _ => return false,
        };
        self.worker = None;
        match result {
            Ok(saved) => {
                self.settings = Some(saved.settings);
                self.notice = saved.notice;
                self.feedback = Some(ovenling_ui::Severity::Success);
                self.validation = None;
                if self.close_after_save {
                    self.exit = true;
                }
            }
            Err(error) => {
                self.notice = error;
                self.feedback = Some(ovenling_ui::Severity::Error);
                self.close_after_save = false;
            }
        }
        true
    }
    fn apply(&mut self) {
        if self.busy() || self.validation_dialog.is_some() {
            return;
        }
        self.shortcuts.cancel();
        self.history.end_group();
        let Some(settings) = self.settings.clone() else {
            return;
        };
        if let Err(error) = settings.validate() {
            self.validation = Some(error.clone());
            self.validation_dialog = Some(error);
            self.close_prompt = false;
            self.close_after_save = false;
            return;
        }
        let (send, receive) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("cookie-cutter-settings-save".into())
            .spawn(move || {
                let _ = send.send(settings.save());
            }) {
            Ok(_) => {
                self.worker = Some(receive);
                self.notice = "Applying settings…".into();
            }
            Err(error) => self.notice = format!("Cannot save settings: {error}"),
        }
    }
    fn discard(&mut self) {
        self.shortcuts.cancel();
        match Settings::load() {
            Ok(settings) => {
                self.settings = Some(settings);
                self.history = History::default();
                self.validation = None;
                self.notice.clear();
            }
            Err(error) => self.notice = error,
        }
    }
    fn history_step(&mut self, redo: bool) {
        if self.busy() {
            return;
        }
        self.shortcuts.cancel();
        if let Some(settings) = &mut self.settings {
            if redo {
                self.history.redo(&mut settings.values);
            } else {
                self.history.undo(&mut settings.values);
            }
            self.validation = settings.validate().err();
            self.notice.clear();
        }
    }
    pub fn capture_shortcut_key(
        &mut self,
        keysym: u32,
        modifiers: egui::Modifiers,
        pressed: bool,
        repeat: bool,
    ) -> bool {
        self.shortcuts
            .capture_key(keysym, modifiers, pressed, repeat)
    }
    pub fn recording_global_shortcut(&self) -> bool {
        self.shortcuts.recording_global()
    }
    pub fn show(&mut self, ctx: &egui::Context) {
        self.show_settings(ctx);
        ovenling_ui::show_toast(ctx);
        if self.about {
            let icon = self.brand.get_or_insert_with(|| chrome::brand(ctx)).id();
            if ovenling_ui::about_dialog(
                ctx,
                "Cookie Cutter",
                env!("CARGO_PKG_VERSION"),
                option_env!("OVENLING_REVISION").unwrap_or("Local build"),
                Some(icon),
                true,
            ) {
                self.about = false;
            }
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.history.end_group();
        }
        let mut style = (*ctx.style()).clone();
        let dark = self.appearance.dark(ctx);
        ovenling_ui::settings_style(&mut style, dark);
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::new(
                ovenling_ui::PAGE_SIZE,
                egui::FontFamily::Name("Settings heading".into()),
            ),
        );
        ctx.set_style(style);
        use ovenling_ui::Command;
        let blocked = self.about
            || self.shortcuts.captures_keyboard()
            || self.validation_dialog.is_some()
            || self.close_prompt
            || self.busy();
        let step = ovenling_ui::category_step(ctx, blocked);
        if step != 0 {
            let index = CATEGORIES
                .iter()
                .position(|(k, _)| *k == self.category)
                .unwrap_or(0);
            let next = (index as i32 + step).rem_euclid(CATEGORIES.len() as i32) as usize;
            self.category = CATEGORIES[next].0;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new(("settings-tab", self.category))));
        }
        match ovenling_ui::command(ctx, blocked) {
            Some(Command::Apply) => self.apply(),
            Some(Command::Undo) => self.history_step(false),
            Some(Command::Redo) => self.history_step(true),
            Some(Command::Close) => self.request_close(),
            None => {}
        }
        if ovenling_ui::show_identity(ctx, self.server_frame) {
            chrome::title(ctx, self.brand.get_or_insert_with(|| chrome::brand(ctx)));
        }
        let busy = self.busy();
        let dirty: Vec<_> = self
            .settings
            .as_ref()
            .map(|s| s.changed().into_iter().map(|p| p.join(".")).collect())
            .unwrap_or_default();
        let count = dirty.len();
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new("dirty-settings"), std::sync::Arc::new(dirty))
        });
        let mut offset = None;
        if !cfg!(test) {
            ovenling_ui::remember_size(ctx, "Cookie Cutter", ctx.content_rect().size());
            let page = if self.category == "tools" {
                format!("tools.{}", fields::TOOLS[self.tool].0)
            } else {
                self.category.to_owned()
            };
            if let Some((page, y)) = ovenling_ui::remember(ctx, "Cookie Cutter", &page, self.scroll)
            {
                self.restore_page(&page);
                offset = Some(y);
            }
        }
        if let Some(kind) = self.feedback.take() {
            ovenling_ui::toast(
                ctx,
                if self.notice.is_empty() {
                    "Settings applied"
                } else {
                    &self.notice
                },
                kind,
            );
        }
        let changes = if count == 0 {
            "No unsaved changes".into()
        } else {
            format!(
                "{count} unsaved change{}",
                if count == 1 { "" } else { "s" }
            )
        };
        let status = self
            .validation
            .as_ref()
            .unwrap_or(if self.notice.is_empty() {
                &changes
            } else {
                &self.notice
            });
        let actions = chrome::footer(
            ctx,
            chrome::Footer {
                status,
                error: self.validation.is_some(),
                can_undo: !busy && self.history.can_undo(),
                can_redo: !busy && self.history.can_redo(),
                can_apply: !busy && count > 0,
                can_discard: !busy && count > 0,
                busy,
            },
        );
        if actions.about && !blocked {
            self.about = true;
        }
        if actions.undo {
            self.history_step(false);
        }
        if actions.redo {
            self.history_step(true);
        }
        if actions.discard {
            self.discard();
        }
        if actions.apply {
            self.apply();
        }
        let busy = self.busy();
        if self.settings.is_none() {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("Settings unavailable");
                ui.label(&self.notice);
                if ui.button("Try again").clicked() {
                    self.discard();
                }
            });
            self.close_dialog(ctx);
            return;
        }
        chrome::categories(ctx, &mut self.category);
        let shortcuts_page = self.category == "shortcuts";
        if !shortcuts_page {
            self.shortcuts.cancel();
        }
        let tool_page = self.category == "tools";
        if tool_page {
            egui::SidePanel::left("settings-tools")
                .resizable(false)
                .exact_width(if ctx.content_rect().width() < 960. {
                    160.
                } else {
                    186.
                })
                .frame(egui::Frame::new().fill(ovenling_ui::tone(dark, chrome::SIDEBAR)))
                .show(ctx, |ui| {
                    scroll_section(ui, 16, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        tool_rail(ui, &mut self.tool, &mut self.expanded);
                    });
                });
        }
        let has_preview = tool_page || matches!(self.category, "capture" | "editor");
        let available = ctx.available_rect().width();
        let show_preview = has_preview && available >= 730.;
        if show_preview {
            // Keep a single column usable. Once the preview reaches 510 points,
            // give the next increment of width to a second column of settings.
            let preview_width = (available * 0.51)
                .min(available - 425.)
                .min((available - 840.).max(510.))
                .max(available - 1460.)
                .max(310.);
            egui::SidePanel::right("settings-preview")
                .resizable(false)
                .exact_width(preview_width)
                .frame(
                    egui::Frame::new()
                        .fill(ovenling_ui::tone(dark, chrome::BODY))
                        .inner_margin(20),
                )
                .show(ctx, |ui| {
                    // Preview receives the pane's finite height, including on short windows.
                    if tool_page {
                        self.preview.show(
                            ui,
                            &self.settings.as_ref().unwrap().values,
                            fields::TOOLS[self.tool].0,
                            self.profile,
                        );
                    } else {
                        self.preview.settings(
                            ui,
                            &self.settings.as_ref().unwrap().values,
                            self.category,
                        );
                    }
                });
        }
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("inherited-settings"),
                self.settings.as_ref().unwrap().defaults.clone(),
            )
        });
        let before = self.settings.as_ref().unwrap().values.clone();
        let focused_before = ctx.memory(|memory| memory.focused());
        let typing_before =
            focused_before.filter(|id| egui::text_edit::TextEditState::load(ctx, *id).is_some());
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ovenling_ui::tone(dark, chrome::BODY)))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    let mut area = egui::ScrollArea::vertical()
                        .id_salt((self.category, self.tool))
                        .auto_shrink([false, false]);
                    if let Some(y) = offset {
                        area = area.vertical_scroll_offset(y);
                    }
                    self.scroll = area
                        .show(ui, |ui| {
                            egui::Frame::new().inner_margin(20).show(ui, |ui| {
                                if !tool_page {
                                    ui.set_max_width(ui.available_width().min(1440.));
                                }
                                crate::test_geometry::record(
                                    ui.ctx(),
                                    "Settings form",
                                    ui.max_rect(),
                                );
                                if tool_page {
                                    let (tool, name) = fields::TOOLS[self.tool];
                                    tool_form(
                                        ui,
                                        &mut self.settings.as_mut().unwrap().values,
                                        tool,
                                        name,
                                        &mut self.profile,
                                    );
                                } else if shortcuts_page {
                                    let settings = self.settings.as_mut().unwrap();
                                    self.shortcuts.applied_capture = settings
                                        .inherited_capture
                                        .as_deref()
                                        .map(|keys| {
                                            super::shortcuts::capture_chords(
                                                &settings.original,
                                                keys,
                                            )
                                        })
                                        .unwrap_or_default();
                                    self.shortcuts.show(
                                        ui,
                                        &mut settings.values,
                                        settings.inherited_capture.as_deref(),
                                    );
                                } else {
                                    let section = self.category;
                                    let timeout = notification_timeout(
                                        &self.settings.as_ref().unwrap().values,
                                    );
                                    super::pages::show(
                                        ui,
                                        &mut self.settings.as_mut().unwrap().values,
                                        section,
                                        timeout,
                                    );
                                }
                                if has_preview && !show_preview {
                                    ui.separator();
                                    // Remaining height can be zero after a long form. Reserve
                                    // a viewport-sized child so the preview stays scrollable.
                                    let width = ui.available_width();
                                    let height = (width * 340. / 380. + 60.)
                                        .min(ui.clip_rect().height())
                                        .clamp(80., 592.);
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::new(width, height),
                                        egui::Sense::hover(),
                                    );
                                    let mut preview_ui = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::top_down(egui::Align::Min)),
                                    );
                                    if tool_page {
                                        self.preview.show(
                                            &mut preview_ui,
                                            &self.settings.as_ref().unwrap().values,
                                            fields::TOOLS[self.tool].0,
                                            self.profile,
                                        );
                                    } else {
                                        self.preview.settings(
                                            &mut preview_ui,
                                            &self.settings.as_ref().unwrap().values,
                                            self.category,
                                        );
                                    }
                                }
                            });
                        })
                        .state
                        .offset
                        .y;
                });
            });
        let settings = self.settings.as_mut().unwrap();
        self.shortcuts.dialog(
            ctx,
            &mut settings.values,
            settings.inherited_capture.as_deref(),
        );
        if before != self.settings.as_ref().unwrap().values {
            let now = ctx.input(|i| i.time);
            let group = (!shortcuts_page)
                .then(|| {
                    ctx
                .dragged_id()
                .or_else(|| ctx.drag_stopped_id())
                .or_else(|| ctx.memory(|m| m.focused()))
                // Enter may release focus in the same frame as the last digit.
                .or(focused_before)
                })
                .flatten();
            if let Some(id) = typing_before {
                self.history.keep_group_alive(id, now);
            }
            self.history
                .record(before, &self.settings.as_ref().unwrap().values, group, now);
            self.validation = self.settings.as_ref().unwrap().validate().err();
            self.notice.clear();
        }
        if ctx.input(|i| i.pointer.any_released())
            || focused_before != ctx.memory(|memory| memory.focused())
        {
            self.history.end_group();
        }
        self.close_dialog(ctx);
        self.validation_dialog(ctx);
    }
    fn validation_dialog(&mut self, ctx: &egui::Context) {
        let Some(error) = &self.validation_dialog else {
            return;
        };
        let modal = super::dialogs::show(
            ctx,
            "settings-invalid-values",
            "Invalid settings",
            "Close",
            1,
            |ui| {
                ovenling_ui::banner(ui, ovenling_ui::Severity::Error, error);
                ovenling_ui::error_actions(ui, error, false);
                ui.add_space(ovenling_ui::GAP_MD);
                super::dialogs::description(
                    ui,
                    "Your changes have not been saved. Correct the value and try Apply again.",
                );
            },
            |ui| super::dialogs::button(ui, "OK", "Invalid settings OK", true, true).clicked(),
        );
        if modal.inner || modal.should_close() {
            self.validation_dialog = None;
        }
    }
    fn close_dialog(&mut self, ctx: &egui::Context) {
        if !self.close_prompt {
            return;
        }
        let busy = self.busy();
        let modal = egui::Modal::new(egui::Id::new("settings-unsaved-changes")).show(ctx, |ui| {
            let c = ovenling_ui::unsaved(ui, None, busy, false);
            for (label, response) in [
                ("Cancel", c.keep),
                ("Discard", c.discard),
                ("Apply", c.apply),
            ] {
                crate::test_geometry::record(
                    ctx,
                    &format!("Unsaved changes {label}"),
                    response.rect,
                );
            }
            c.choice
        });
        use ovenling_ui::Decision;
        let (apply, discard, cancel) = (
            modal.inner == Some(Decision::Apply),
            modal.inner == Some(Decision::Discard),
            modal.inner == Some(Decision::KeepEditing),
        );
        if apply {
            self.close_after_save = true;
            self.apply();
        } else if discard {
            self.exit = true;
        }
        if cancel || modal.should_close() {
            self.close_prompt = false;
            self.close_after_save = false;
        }
    }
}
fn profile_selector(ui: &mut egui::Ui, profile: &mut u8) {
    ui.label(
        egui::RichText::new("Profile")
            .size(ovenling_ui::BODY_SIZE)
            .color(ovenling_ui::muted(ui)),
    );
    let response = egui::ComboBox::from_id_salt("settings-profile")
        .icon(ovenling_ui::chevron)
        .width(ui.available_width())
        .selected_text(if *profile == 0 {
            "Default".into()
        } else {
            format!("Profile {profile}")
        })
        .show_ui(ui, |ui| {
            for value in 0..=9 {
                let label = if value == 0 {
                    "Default".into()
                } else {
                    format!("Profile {value}")
                };
                let response = ui.selectable_value(profile, value, &label);
                crate::test_geometry::record(ui.ctx(), &format!("Select {label}"), response.rect);
            }
        });
    crate::test_geometry::record(ui.ctx(), "Profile selector", response.response.rect);
}

fn tool_form(ui: &mut egui::Ui, values: &mut Value, tool: &str, name: &str, profile: &mut u8) {
    let section = fields::tool_section(tool);
    let has_profiles = section.is_some() && tool != "qr";
    let subtitle = if tool == "smart_censor" {
        "Find and obscure text in a selected area.".into()
    } else if tool == "qr" {
        "Outlines and markers for detected QR codes.".into()
    } else if *profile > 0 {
        format!("Shortcut {profile} in the editor.")
    } else {
        match tool {
            "text" => "Default appearance for new text.",
            _ => "Default appearance for new annotations.",
        }
        .into()
    };
    if has_profiles && ui.available_width() >= 640. {
        ui.horizontal_top(|ui| {
            let control_width = (ui.available_width() - 46.) / 2.;
            let heading_width = (ui.available_width() - control_width - 8.).max(0.);
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(heading_width, 64.), egui::Sense::hover());
            let mut heading = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            heading.heading(name);
            heading.add(egui::Label::new(&subtitle).wrap());
            ui.allocate_ui_with_layout(
                Vec2::new(control_width, 64.),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.scope(|ui| {
                        ui.set_width((ui.available_width() - ovenling_ui::RESET_SIZE - 8.).max(1.));
                        profile_selector(ui, profile);
                    });
                },
            );
        });
    } else {
        ui.heading(name);
        ui.label(&subtitle);
        if has_profiles {
            ui.add_space(ovenling_ui::GAP_SM);
            ui.scope(|ui| {
                ui.set_width((ui.available_width() - ovenling_ui::RESET_SIZE - 8.).max(1.));
                profile_selector(ui, profile);
            });
        }
    }
    ui.add_space(ovenling_ui::GAP_SM);
    ui.spacing_mut().item_spacing.y = 0.;
    ui.add(egui::Separator::default().spacing(2.));
    tool_visibility(ui, values, tool);
    ui.add_space(20.);
    let Some(defaults) = section else {
        return;
    };
    let profile = if has_profiles { *profile } else { 0 };
    let path = if profile == 0 {
        format!("tools.{defaults}")
    } else {
        format!("profiles.{profile}.{defaults}")
    };
    let table = if profile == 0 {
        values
            .get_mut("tools")
            .and_then(|tools| tools.get_mut(defaults))
    } else {
        values
            .get_mut("profiles")
            .and_then(|profiles| profiles.get_mut(profile.to_string()))
            .and_then(|tools| tools.get_mut(defaults))
    };
    if let Some(table) = table.and_then(Value::as_table_mut) {
        let mut filled = fields::complete(table, &path, 3000);
        let before = filled.clone();
        fields::tool_controls(ui, &mut filled, &path, tool);
        for (key, value) in filled {
            if before.get(&key) != Some(&value) {
                table.insert(key, value);
            }
        }
    }
    if tool == "step" {
        ui.add_space(22.);
        let width = if ui.available_width() >= 764. {
            (ui.available_width() - 46.) / 2.
        } else {
            ui.available_width()
        };
        ui.scope(|ui| {
            ui.set_max_width(width);
            super::widgets::groups(ui, &["Numbering"], "Tool section", |ui, _| {
                if let Some(editor) = values.get_mut("editor").and_then(Value::as_table_mut) {
                    fields::section_controls(ui, editor, "editor", &["step_counter_start"]);
                }
            });
        });
    }
}

fn notification_timeout(values: &Value) -> i64 {
    values["notifications"]["timeout_ms"]
        .as_integer()
        .unwrap_or(3000)
}
fn tool_group(tool: &str) -> Option<usize> {
    match tool {
        "rectangle" | "star" | "heart" | "polygon" | "triangle" | "diamond" | "hexagon"
        | "ellipse" => Some(0),
        "highlight" | "blur_highlight" => Some(1),
        "blur" | "pixelate" | "strong_blur" | "strong_pixelate" | "smart_censor" => Some(2),
        _ => None,
    }
}

fn tool_rail(ui: &mut egui::Ui, tool: &mut usize, expanded: &mut [bool; 3]) {
    // Reserve the background behind every row's hover, focus, icon and text shapes.
    let background = ui.painter().add(egui::Shape::Noop);
    let mut rects = [None; fields::TOOLS.len()];
    let mut start = 0;
    let mut previous_group = None;
    while start < fields::TOOLS.len() {
        let group = tool_group(fields::TOOLS[start].0);
        let end = (start + 1..fields::TOOLS.len())
            .find(|&index| tool_group(fields::TOOLS[index].0) != group)
            .unwrap_or(fields::TOOLS.len());
        if group != previous_group && (group.is_some() || previous_group.is_some()) {
            ui.add_space(ovenling_ui::GAP_XS);
            ui.separator();
            ui.add_space(ovenling_ui::GAP_XS);
        }
        let mut rows = |ui: &mut egui::Ui, marker_visible: bool| {
            for (offset, (_, label)) in fields::TOOLS[start..end].iter().enumerate() {
                let index = start + offset;
                ui.horizontal(|ui| {
                    if group.is_some() {
                        ui.add_space(ovenling_ui::GAP_XL);
                    }
                    let response = rail_row(ui, label, *tool == index, None);
                    if marker_visible {
                        rects[index] = Some(Rect::from_min_max(
                            response.rect.min - Vec2::new(14., 0.),
                            response.rect.max + Vec2::new(8., 0.),
                        ));
                    }
                    crate::test_geometry::record(ui.ctx(), label, response.rect);
                    if response.clicked() {
                        *tool = index;
                    }
                });
            }
        };
        if let Some(group) = group {
            let name = ["Shapes", "Highlights", "Privacy"][group];
            let id = ui.make_persistent_id(("settings-tool-group", name));
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                expanded[group],
            );
            state.set_open(expanded[group]);
            if rail_row(ui, name, false, Some(expanded[group])).clicked() {
                expanded[group] = !expanded[group];
                state.set_open(expanded[group]);
            }
            // Partially revealed rows keep their full geometry but cannot take input.
            let interactive = state.openness(ui.ctx()) >= 1.;
            let marker_visible = expanded[group] && interactive;
            state.show_body_unindented(ui, |ui| {
                ui.add_enabled_ui(interactive, |ui| rows(ui, marker_visible));
            });
        } else {
            rows(ui, true);
        }
        previous_group = group;
        start = end;
    }
    if let Some(rect) = tool_marker(ui, *tool, &rects) {
        let border_rect = Rect::from_min_max(rect.min, Pos2::new(rect.left() + 4., rect.bottom()));
        ui.painter().set(
            background,
            egui::epaint::RectShape::filled(
                rect,
                4.,
                ovenling_ui::selected_fill(ui.visuals().dark_mode),
            )
            .with_round_to_pixels(false),
        );
        // Keep the border visible when the pointer's hover fill covers the row.
        ui.painter().add(
            egui::epaint::RectShape::filled(border_rect, 0., ovenling_ui::surface(ui, ACCENT))
                .with_round_to_pixels(false),
        );
        crate::test_geometry::record(
            ui.ctx(),
            "Active tool highlight",
            rect.intersect(ui.clip_rect()),
        );
        let visible_border = border_rect.intersect(ui.clip_rect());
        if visible_border.is_positive() {
            crate::test_geometry::record(ui.ctx(), "Active tool border", visible_border);
        }
    }
}

#[derive(Clone)]
struct ToolMarker {
    tool: usize,
    from: Rect,
    target: Rect,
    started: f64,
    frame: u64,
}

impl ToolMarker {
    fn rect(&self, now: f64, duration: f32) -> Rect {
        if self.from == self.target {
            return self.target;
        }
        let progress = if duration > 0. {
            ((now - self.started) as f32 / duration).clamp(0., 1.)
        } else {
            1.
        };
        self.from
            .lerp_towards(&self.target, egui::emath::easing::cubic_in_out(progress))
    }
}

fn tool_marker(
    ui: &egui::Ui,
    tool: usize,
    rects: &[Option<Rect>; fields::TOOLS.len()],
) -> Option<Rect> {
    let id = ui.make_persistent_id("settings-tool-marker");
    let Some(target) = rects[tool].filter(|rect| rect.intersects(ui.clip_rect())) else {
        // Closing a selected category or scrolling it out clears the old target.
        ui.ctx().data_mut(|data| data.remove::<ToolMarker>(id));
        return None;
    };
    let now = ui.input(|input| input.time);
    let frame = ui.ctx().cumulative_frame_nr();
    let duration = ovenling_ui::motion_duration(ui);
    let previous = ui.ctx().data(|data| data.get_temp::<ToolMarker>(id));
    let mut marker = ToolMarker {
        tool,
        from: target,
        target,
        started: now,
        frame,
    };
    if let Some(previous) = previous.filter(|previous| {
        previous.frame + 1 >= frame && rects[previous.tool] == Some(previous.target)
    }) {
        // Animate only selection changes. Layout and scroll changes already move
        // the row; following its current rect avoids travelling through stale UI.
        marker = if previous.tool == tool {
            ToolMarker { frame, ..previous }
        } else {
            ToolMarker {
                from: previous.rect(now, duration),
                ..marker
            }
        };
    }
    let rect = marker.rect(now, duration);
    if rect != target {
        ui.ctx().request_repaint();
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, marker));
    Some(rect)
}

fn tool_visibility(ui: &mut egui::Ui, values: &mut Value, tool: &str) {
    let Some(disabled) = values["editor"]["disabled_tools"].as_array_mut() else {
        return;
    };
    let key = tool.replace('_', "-");
    let mut visible = !disabled.iter().any(|value| value.as_str() == Some(&key));
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 40.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let response = ui
                .push_id(tool, |ui| {
                    super::widgets::toggle(ui, &mut visible, "Show in toolbar")
                })
                .inner;
            if response.changed() {
                disabled.retain(|value| value.as_str() != Some(&key));
                if !visible {
                    disabled.push(Value::String(key));
                }
            }
        },
    );
}

fn rail_row(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    expanded: Option<bool>,
) -> egui::Response {
    let height = if expanded.is_some() { 30. } else { 34. };
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), height));
    let id = ui.make_persistent_id(("settings-rail", label));
    let result = ui.interact(rect, id, egui::Sense::click());
    if result.gained_focus() {
        result.scroll_to_me(None);
    }
    let selection = super::widgets::motion(ui, id.with("selected"), selected);
    let selected_rect = Rect::from_min_max(
        result.rect.min - Vec2::new(14., 0.),
        result.rect.max + Vec2::new(8., 0.),
    );
    chrome::interaction(ui, &result, selected_rect, selected);
    let color = ui
        .visuals()
        .text_color()
        .lerp_to_gamma(ovenling_ui::surface(ui, ACCENT), selection);
    crate::icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(result.rect.left() + 12., result.rect.center().y),
            Vec2::splat(17.),
        ),
        label,
        color,
    );
    ui.painter().text(
        Pos2::new(result.rect.left() + 30., result.rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(ovenling_ui::BODY_SIZE),
        color,
    );
    if let Some(expanded) = expanded {
        let openness = ui.ctx().animate_bool_responsive(
            ui.make_persistent_id(("settings-tool-group", label)),
            expanded,
        );
        let rotation = egui::emath::Rot2::from_angle(openness * std::f32::consts::FRAC_PI_2);
        let center = Pos2::new(result.rect.right() - 14., result.rect.center().y);
        let points = [Vec2::new(-3., -5.), Vec2::new(2., 0.), Vec2::new(-3., 5.)]
            .map(|point| center + rotation * point);
        ui.painter().add(egui::Shape::line(
            points.to_vec(),
            egui::Stroke::new(ovenling_ui::ICON_STROKE, color),
        ));
    }
    result.widget_info(|| {
        egui::WidgetInfo::selected(
            if expanded.is_some() {
                egui::WidgetType::CollapsingHeader
            } else {
                egui::WidgetType::SelectableLabel
            },
            ui.is_enabled(),
            expanded.unwrap_or(selected),
            label,
        )
    });
    crate::test_geometry::record(ui.ctx(), &format!("Tool group {label}"), result.rect);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[cfg(feature = "visual-tests")]
    #[test]
    fn settings_visual_regression() {
        for dark in [false, true] {
            for (dimensions, scale, layout) in
                [([720., 520.], 1.5, "compact"), ([1120., 760.], 1.0, "wide")]
            {
                let ctx = crate::ui_fonts::settings_context();
                ctx.style_mut(|s| s.animation_time = 0.);
                let mut app = View::from_result(Ok(Settings::test_defaults()));
                app.appearance = ovenling_ui::Appearance::fixed(dark);
                app.category = "save";
                let mut renderer = ovenling_ui::visual::Renderer::default();
                for pass in 0..4 {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            dimensions.into(),
                        )),
                        time: Some(pass as f64 * 0.25),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(scale);
                    let mut frame = ctx.run(raw, |ctx| app.show(ctx));
                    renderer.update(&mut frame);
                    if pass == 3 {
                        let mode = if dark { "dark" } else { "light" };
                        renderer.render(&ctx, frame, dimensions).assert_golden(
                            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                                .join(format!("tests/visual/settings-{layout}-{mode}.png")),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn category_navigation_updates_accessible_settings() {
        let ctx = crate::ui_fonts::settings_context();
        let mut app = View::from_result(Ok(Settings::test_defaults()));
        ctx.enable_accesskit();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1120., 760.),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::PageDown,
                modifiers: egui::Modifiers::CTRL,
                pressed: true,
                physical_key: None,
                repeat: false,
            }],
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| app.show(ctx));
        assert_eq!(app.category, CATEGORIES[1].0);
        let tree = out.platform_output.accesskit_update.expect("settings tree");
        assert!(
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Editor"))
        );
    }

    #[test]
    fn ctrl_f_is_inactive_and_escape_dismisses_about_without_losing_edits() {
        let ctx = crate::ui_fonts::settings_context();
        let mut settings = Settings::test_defaults();
        settings.values["capture"]["include_cursor"] = Value::Boolean(true);
        let before = settings.values.clone();
        let mut view = View::from_result(Ok(settings));
        let key = |key, modifiers| egui::Event::Key {
            key,
            modifiers,
            physical_key: None,
            pressed: true,
            repeat: false,
        };
        let frame = |view: &mut View, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 640.))),
                    events,
                    ..Default::default()
                },
                |ctx| view.show(ctx),
            );
        };
        frame(&mut view, vec![]);
        frame(&mut view, vec![key(egui::Key::F, egui::Modifiers::CTRL)]);
        assert!(!ovenling_ui::tools_open(&ctx));
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry["About"];
        let pos = Pos2::new((x0 + x1) / 2., (y0 + y1) / 2.);
        for pressed in [true, false] {
            frame(
                &mut view,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        frame(&mut view, vec![]);
        assert!(view.about);
        frame(
            &mut view,
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(!view.about && !view.exit && !view.close_prompt);
        assert_eq!(view.settings.unwrap().values, before);
    }

    fn toolbar_frame(
        ctx: &egui::Context,
        values: &mut Value,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Rect) {
        let output = ctx.run(
            egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    tool_visibility(ui, values, "text");
                });
            },
        );
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry["Show in toolbar"];
        (
            output,
            Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)),
        )
    }

    fn checkbox_color(output: &egui::FullOutput, bounds: Rect) -> Color32 {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.rect == bounds => Some(r.fill),
                _ => None,
            })
            .expect("toolbar checkbox")
    }

    #[test]
    fn toolbar_checkbox_animates_without_moving_its_hit_target() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|s| s.animation_time = 0.2);
        let mut values = Settings::test_defaults().values;
        let (initial, bounds) = toolbar_frame(&ctx, &mut values, 0., vec![]);
        assert_eq!(checkbox_color(&initial, bounds), ACCENT);
        values["editor"]["disabled_tools"] = Value::Array(vec![Value::String("text".into())]);
        toolbar_frame(&ctx, &mut values, 0.02, vec![]);
        let (moving, rect) = toolbar_frame(&ctx, &mut values, 0.08, vec![]);
        assert_eq!(rect, bounds);
        let (settled, rect) = toolbar_frame(&ctx, &mut values, 0.5, vec![]);
        assert_eq!(rect, bounds);
        assert_ne!(checkbox_color(&moving, bounds), ACCENT);
        assert_ne!(
            checkbox_color(&moving, bounds),
            checkbox_color(&settled, bounds)
        );
        assert_eq!(checkbox_color(&settled, bounds), Color32::from_gray(66));
    }

    fn navigation_frame(
        ctx: &egui::Context,
        time: f64,
        tool: &mut usize,
        expanded: &mut [bool; 3],
        size: Vec2,
        scroll: f32,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .scroll_offset(Vec2::new(0., scroll))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.;
                            tool_rail(ui, tool, expanded);
                        });
                });
            },
        )
    }

    fn tool_highlights(output: &egui::FullOutput) -> Vec<(Rect, Rect)> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == ovenling_ui::selected_fill(true) => {
                    Some((rect.rect, shape.clip_rect))
                }
                _ => None,
            })
            .collect()
    }

    fn tool_borders(output: &egui::FullOutput) -> Vec<Rect> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == ACCENT && rect.rect.width() == 4. => {
                    Some(rect.rect)
                }
                _ => None,
            })
            .collect()
    }

    fn tool_rect(ctx: &egui::Context, name: &str) -> Rect {
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry[name];
        Rect::from_min_max(Pos2::new(x0 - 14., y0), Pos2::new(x1 + 8., y1))
    }

    #[test]
    fn motion_tool_highlight_and_border_slide_together_as_one_marker() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let mut tool = 0;
        let mut expanded = [true; 3];
        let size = Vec2::new(300., 1400.);
        navigation_frame(&ctx, 0., &mut tool, &mut expanded, size, 0.);
        let initial = navigation_frame(&ctx, 0.01, &mut tool, &mut expanded, size, 0.);
        let old = tool_highlights(&initial)[0].0;
        tool = 3;
        navigation_frame(&ctx, 0.02, &mut tool, &mut expanded, size, 0.);
        let moving = navigation_frame(&ctx, 0.12, &mut tool, &mut expanded, size, 0.);
        let target = tool_rect(&ctx, "Rectangle");
        let highlights = tool_highlights(&moving);
        assert_eq!(
            highlights.len(),
            1,
            "old selections must leave no background"
        );
        let marker = highlights[0].0;
        assert!(marker.top() > old.top() && marker.top() < target.top());
        assert!(marker.left() > old.left() && marker.left() < target.left());
        let background = moving
            .shapes
            .iter()
            .position(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == ovenling_ui::selected_fill(true)))
            .unwrap();
        let text = moving
            .shapes
            .iter()
            .position(|shape| matches!(shape.shape, egui::Shape::Text(_)))
            .unwrap();
        assert!(background < text, "the marker must paint behind row labels");
        assert_eq!(
            tool_borders(&moving),
            vec![Rect::from_min_max(
                marker.min,
                Pos2::new(marker.left() + 4., marker.bottom())
            )],
            "the border must share the moving background's position"
        );
        let settled = navigation_frame(&ctx, 0.3, &mut tool, &mut expanded, size, 0.);
        assert_eq!(tool_highlights(&settled)[0].0, target);
        assert_eq!(
            tool_rect(&ctx, "QR"),
            old,
            "row hit targets must stay fixed"
        );
    }

    #[test]
    fn motion_tool_marker_snaps_on_resize_scroll_and_reduced_motion() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let mut tool = 0;
        let mut expanded = [true; 3];
        let size = Vec2::new(300., 320.);
        navigation_frame(&ctx, 0., &mut tool, &mut expanded, size, 0.);
        navigation_frame(&ctx, 0.01, &mut tool, &mut expanded, size, 0.);
        tool = 3;
        navigation_frame(&ctx, 0.02, &mut tool, &mut expanded, size, 0.);
        navigation_frame(&ctx, 0.08, &mut tool, &mut expanded, size, 0.);
        let resized = Vec2::new(240., 320.);
        let output = navigation_frame(&ctx, 0.1, &mut tool, &mut expanded, resized, 0.);
        assert_eq!(tool_highlights(&output)[0].0, tool_rect(&ctx, "Rectangle"));
        let output = navigation_frame(&ctx, 0.12, &mut tool, &mut expanded, resized, 154.);
        let highlights = tool_highlights(&output);
        assert_eq!(highlights[0].0, tool_rect(&ctx, "Rectangle"));
        let visible = highlights[0].0.intersect(highlights[0].1);
        assert!(visible.height() < highlights[0].0.height());
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        assert_eq!(
            geometry["Active tool highlight"],
            [
                visible.left(),
                visible.top(),
                visible.right(),
                visible.bottom()
            ]
        );
        let hidden = navigation_frame(&ctx, 0.13, &mut tool, &mut expanded, resized, 300.);
        assert!(tool_highlights(&hidden).is_empty());
        let returned = navigation_frame(&ctx, 0.14, &mut tool, &mut expanded, resized, 154.);
        assert_eq!(
            tool_highlights(&returned)[0].0,
            tool_rect(&ctx, "Rectangle")
        );
        ctx.style_mut(|style| style.animation_time = 0.);
        tool = 4;
        let output = navigation_frame(&ctx, 0.16, &mut tool, &mut expanded, resized, 154.);
        assert_eq!(tool_highlights(&output).len(), 1);
        assert_eq!(tool_highlights(&output)[0].0, tool_rect(&ctx, "Star"));
    }

    #[test]
    fn motion_tool_marker_hides_for_closed_children_and_returns_at_current_geometry() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let mut tool = 3;
        let mut expanded = [true; 3];
        let size = Vec2::new(300., 1400.);
        navigation_frame(&ctx, 0., &mut tool, &mut expanded, size, 0.);
        expanded[0] = false;
        let closing = navigation_frame(&ctx, 0.02, &mut tool, &mut expanded, size, 0.);
        assert!(tool_highlights(&closing).is_empty());
        assert!(tool_borders(&closing).is_empty());
        for frame in 2..=20 {
            navigation_frame(
                &ctx,
                frame as f64 * 0.02,
                &mut tool,
                &mut expanded,
                size,
                0.,
            );
        }
        expanded[0] = true;
        navigation_frame(&ctx, 0.42, &mut tool, &mut expanded, size, 0.);
        let mut open = None;
        for frame in 22..=40 {
            let output = navigation_frame(
                &ctx,
                frame as f64 * 0.02,
                &mut tool,
                &mut expanded,
                size,
                0.,
            );
            if !tool_highlights(&output).is_empty() {
                assert_eq!(tool_highlights(&output)[0].0, tool_rect(&ctx, "Rectangle"));
                open = Some(output);
            }
        }
        assert!(open.is_some(), "the selected child must regain its marker");
    }

    #[test]
    fn motion_tool_marker_follows_rows_moved_by_other_categories() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let mut tool = 11;
        let mut expanded = [true; 3];
        let size = Vec2::new(300., 1400.);
        navigation_frame(&ctx, 0., &mut tool, &mut expanded, size, 0.);
        expanded[0] = false;
        for frame in 1..=20 {
            let output = navigation_frame(
                &ctx,
                frame as f64 * 0.02,
                &mut tool,
                &mut expanded,
                size,
                0.,
            );
            assert_eq!(tool_highlights(&output)[0].0, tool_rect(&ctx, "Arrow"));
        }
    }

    fn rail_frame(
        ctx: &egui::Context,
        time: f64,
        selected: bool,
        expanded: Option<bool>,
    ) -> (egui::FullOutput, Rect) {
        let mut bounds = Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(240., 200.))),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    bounds = rail_row(ui, "Shapes", selected, expanded).rect;
                });
            },
        );
        (output, bounds)
    }

    fn chevron_shapes(output: &egui::FullOutput, bounds: Rect) -> Vec<egui::Shape> {
        output
            .shapes
            .iter()
            .filter_map(|shape| {
                let painted = shape.shape.visual_bounding_rect();
                (painted.width() > 0.
                    && painted.left() >= bounds.right() - 28.
                    && painted.right() <= bounds.right())
                .then(|| shape.shape.clone())
            })
            .collect()
    }

    #[test]
    fn motion_tool_group_chevron_stays_visible_and_rotates_between_open_and_closed() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let (closed, bounds) = rail_frame(&ctx, 0., false, Some(false));
        let closed = chevron_shapes(&closed, bounds);
        assert!(
            !closed.is_empty(),
            "closed categories need a visible chevron"
        );
        let (moving, _) = rail_frame(&ctx, 0.02, false, Some(true));
        let moving = chevron_shapes(&moving, bounds);
        assert!(!moving.is_empty());
        assert_ne!(moving, closed, "the chevron must rotate while opening");
        let mut open = moving.clone();
        for frame in 2..=20 {
            open = chevron_shapes(
                &rail_frame(&ctx, frame as f64 * 0.02, false, Some(true)).0,
                bounds,
            );
        }
        assert_ne!(
            moving, open,
            "opening must pass through an intermediate angle"
        );
    }

    #[test]
    fn motion_tool_selection_transitions_its_color_without_moving_the_hit_target() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let (idle, bounds) = rail_frame(&ctx, 0., false, None);
        rail_frame(&ctx, 0.02, true, None);
        let (moving, moving_bounds) = rail_frame(&ctx, 0.04, true, None);
        let color = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == "Shapes" => {
                        Some(text.galley.job.sections[0].format.color)
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_ne!(color(&moving), color(&idle));
        assert_ne!(
            color(&moving),
            ACCENT,
            "selection must pass through an intermediate color"
        );
        assert_eq!(moving_bounds, bounds);
    }

    #[test]
    fn motion_tool_groups_reveal_and_hide_their_contents_over_multiple_frames() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "tools";
        let frame = |view: &mut View, time| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1424., 1800.))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
            ctx.data(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
            })["Arrow"][1]
        };
        let open = frame(&mut view, 0.);
        view.expanded[0] = false;
        let closing = frame(&mut view, 0.02);
        let mut closed = closing;
        for index in 2..=20 {
            closed = frame(&mut view, index as f64 * 0.02);
        }
        assert!(
            closing > closed && closing < open,
            "group jumped from {open} to {closing}; closed {closed}"
        );
        view.expanded[0] = true;
        let opening = frame(&mut view, 0.42);
        assert!(opening > closed && opening < open);
        assert!(!view.settings.unwrap().dirty());
    }

    #[test]
    fn step_number_lives_in_step_tools_without_changing_settings_while_browsing() {
        let (_, editor_geometry) = render(1424., 1000., "editor");
        assert!(!editor_geometry.contains_key("First step number"));
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "tools";
        view.tool = fields::TOOLS
            .iter()
            .position(|(key, _)| *key == "step")
            .unwrap();
        view.profile = 2;
        view.settings.as_mut().unwrap().values["editor"]["step_counter_start"] = Value::Integer(7);
        let before = view.settings.as_ref().unwrap().values.clone();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2532., 1388.))),
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                view.show(ctx);
            },
        );
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let first = geometry
            .get("First step number")
            .expect("Step numbering control");
        assert!(geometry.contains_key("Tool section Numbering"));
        assert!(first[2] - first[0] <= 700.);
        assert_eq!(view.settings.as_ref().unwrap().values, before);
        let [x0, y0, x1, y1] = geometry["Increase First step number"];
        let position = Pos2::new((x0 + x1) / 2., (y0 + y1) / 2.);
        for pressed in [true, false] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2532., 1388.))),
                    events: vec![
                        egui::Event::PointerMoved(position),
                        egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ctx| view.show(ctx),
            );
        }
        let values = &view.settings.as_ref().unwrap().values;
        assert_eq!(values["editor"]["step_counter_start"].as_integer(), Some(8));
        assert_eq!(
            values["profiles"], before["profiles"],
            "numbering must keep its global semantics"
        );
    }
    fn render(
        width: f32,
        height: f32,
        category: &'static str,
    ) -> (View, std::collections::BTreeMap<String, [f32; 4]>) {
        render_integrations(width, height, category, false)
    }
    fn render_integrations(
        width: f32,
        height: f32,
        category: &'static str,
        enabled: bool,
    ) -> (View, std::collections::BTreeMap<String, [f32; 4]>) {
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        for integration in ["rolling_pin", "pantry"] {
            view.settings.as_mut().unwrap().values[integration]["enable"] =
                toml::Value::Boolean(enabled);
        }
        view.category = category;
        for _ in 0..3 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
        }
        let geometry = ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        (view, geometry)
    }
    #[test]
    fn settings_thumbs_are_visible_at_the_pane_edge_and_draggable() {
        for (category, dark) in [
            ("editor", false),
            ("editor", true),
            ("tools", false),
            ("tools", true),
        ] {
            let ctx = crate::ui_fonts::settings_context();
            let mut view = View::new();
            view.settings = Some(Settings::test_defaults());
            view.appearance = ovenling_ui::Appearance::fixed(dark);
            view.category = category;
            view.expanded = [true; 3];
            let mut frame = |events| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1160., 520.))),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        crate::test_geometry::begin_pass(ctx);
                        view.show(ctx);
                    },
                );
                let geometry: std::collections::BTreeMap<String, [f32; 4]> =
                    ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
                let edge = if category == "tools" {
                    geometry["Settings form"][0] - 20.
                } else {
                    geometry["Preview frame"][0] - 20.
                };
                let track = ctx.style().visuals.extreme_bg_color;
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r)
                        if (r.rect.right() - edge).abs() < 1.
                            && (r.rect.width() - 10.).abs() < 0.5
                            && r.rect.height() > 20.
                            && r.fill != track
                            && r.fill.a() > 0 =>
                    {
                        Some(r.rect)
                    }
                    _ => None,
                })
            };
            for _ in 0..4 {
                frame(vec![]);
            }
            let thumb = frame(vec![]).unwrap_or_else(|| panic!("missing {category} thumb"));
            let pos = thumb.center();
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            frame(vec![egui::Event::PointerMoved(pos + Vec2::new(0., 48.))]);
            let moved = frame(vec![]).unwrap();
            assert!(
                moved.top() > thumb.top() + 20.,
                "{category} (dark={dark}): {thumb:?} -> {moved:?}"
            );
        }
    }

    #[test]
    fn scrolling_settings_reserve_a_gutter_beside_the_form() {
        for (width, category) in [
            (720., "editor"),
            (1424., "editor"),
            (720., "shortcuts"),
            (1424., "shortcuts"),
        ] {
            let (_, geometry) = render(width, 520., category);
            let pane_right = if category == "editor" && width >= 1240. {
                geometry["Preview frame"][0] - 20.
            } else {
                width
            };
            let content_right = geometry["Settings form"][2];
            let gutter = pane_right - 20. - content_right;
            assert!(
                gutter >= 8.,
                "{width}px category {category}: scrollbar needs its own space, got {gutter}px"
            );
        }
    }

    #[test]
    fn integration_fields_and_actions_follow_the_toggle() {
        for enabled in [false, true] {
            for (tab, label) in [
                ("rolling_pin", "Rolling Pin executable"),
                ("pantry", "Pantry executable"),
                ("capture", "Include Rolling Pin images"),
                ("editor", "Show Pin"),
                ("shortcuts", "Shortcut action pin"),
            ] {
                let (_, geometry) = render_integrations(1424., 1400., tab, enabled);
                assert_eq!(geometry.contains_key(label), enabled, "{tab} {label}");
            }
        }
    }

    #[test]
    fn rolling_pin_page_exposes_integration_without_a_pin_policy_preview() {
        let (_, geometry) = render(1424., 820., "rolling_pin");
        assert!(geometry.contains_key("Enable Rolling Pin integration"));
        assert!(!geometry.contains_key("Rolling Pin executable"));
        assert!(!geometry.contains_key("Preview frame"));
        assert!(!geometry.contains_key("Default opacity"));
        assert!(!geometry.contains_key("Maximum pins"));
        assert!(CATEGORIES.iter().all(|(key, _)| *key != "pin"));
    }

    #[test]
    fn invalid_apply_shows_modal_and_preserves_the_draft_for_every_save_entry() {
        for trigger in ["Apply settings", "Ctrl+S", "Unsaved changes Apply"] {
            let ctx = crate::ui_fonts::settings_context();
            let mut view = View::new();
            view.settings = Some(Settings::test_defaults());
            let before = view.settings.as_ref().unwrap().values.clone();
            view.settings.as_mut().unwrap().values["pantry"]["command"] =
                Value::String(String::new());
            let draft = view.settings.as_ref().unwrap().values.clone();
            view.history.record(before, &draft, None, 0.);
            view.validation = view.settings.as_ref().unwrap().validate().err();
            if trigger == "Unsaved changes Apply" {
                view.request_close();
            }
            let frame = |view: &mut View, events| {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(720., 520.))),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        crate::test_geometry::begin_pass(ctx);
                        view.show(ctx);
                    },
                );
            };
            let geometry = || -> std::collections::BTreeMap<String, [f32; 4]> {
                ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap())
            };
            let key = |key, modifiers| {
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]
            };
            for _ in 0..3 {
                frame(&mut view, vec![]);
            }
            if trigger == "Ctrl+S" {
                frame(&mut view, key(egui::Key::S, egui::Modifiers::CTRL));
            } else {
                let [x0, y0, x1, y1] = geometry()[trigger];
                let pos = Pos2::new((x0 + x1) / 2., (y0 + y1) / 2.);
                for pressed in [true, false] {
                    frame(
                        &mut view,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                }
            }
            for _ in 0..3 {
                frame(&mut view, vec![]);
            }
            let bounds = geometry();
            assert!(
                bounds.contains_key("Invalid settings dialog"),
                "{trigger} did not show the error"
            );
            assert!(!view.busy());
            assert!(!view.exit);
            assert!(!view.close_prompt && !view.close_after_save);
            assert_eq!(view.settings.as_ref().unwrap().values, draft);
            frame(&mut view, key(egui::Key::Z, egui::Modifiers::CTRL));
            frame(&mut view, key(egui::Key::S, egui::Modifiers::CTRL));
            assert_eq!(
                view.settings.as_ref().unwrap().values,
                draft,
                "modal allowed background undo"
            );
            assert!(!view.busy());
            frame(&mut view, key(egui::Key::Escape, egui::Modifiers::NONE));
            frame(&mut view, vec![]);
            assert!(!geometry().contains_key("Invalid settings dialog"));
            assert_eq!(view.settings.as_ref().unwrap().values, draft);
        }
    }

    #[test]
    fn unsaved_dialog_centers_its_heading_and_keeps_equal_actions_inside_the_window() {
        for size in [Vec2::new(720., 520.), Vec2::new(1424., 1000.)] {
            let ctx = crate::ui_fonts::settings_context();
            let mut view = View::new();
            view.settings = Some(Settings::test_defaults());
            view.close_prompt = true;
            let mut output = None;
            for _ in 0..3 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        crate::test_geometry::begin_pass(ctx);
                        view.show(ctx);
                    },
                ));
            }
            let geometry: std::collections::BTreeMap<String, [f32; 4]> =
                ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
            let rect = |name| {
                let [x0, y0, x1, y1] = geometry[name];
                Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1))
            };
            let cancel = rect("Unsaved changes Cancel");
            let discard = rect("Unsaved changes Discard");
            let apply = rect("Unsaved changes Apply");
            let actions = cancel.union(discard).union(apply);
            let title = output
                .unwrap()
                .shapes
                .into_iter()
                .find_map(|shape| match shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Unsaved changes" => {
                        Some(text.galley.rect.translate(text.pos.to_vec2()))
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                (title.center().x - actions.center().x).abs() < 1.,
                "dialog heading must be centered over its actions"
            );
            assert!(
                discard.left() < cancel.left() && cancel.left() < apply.left(),
                "the primary Apply action belongs at the right"
            );
            for button in [cancel, discard, apply] {
                assert!((button.width() - apply.width()).abs() < 1. && button.height() == 36.);
                assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(button));
            }
        }
    }

    #[test]
    fn settings_title_keeps_only_the_app_identity() {
        for (width, height) in [(720., 520.), (1424., 1000.)] {
            let (_, geometry) = render(width, height, "tools");
            assert_eq!(geometry.contains_key("Cookie Cutter icon"), !cfg!(windows));
            assert!(!geometry.contains_key("Close settings"));
        }
    }

    #[test]
    fn wide_layout_keeps_categories_in_one_column_and_footer_inside_window() {
        let (view, geometry) = render(1424., 1000., "tools");
        for (_, name) in CATEGORIES {
            let rect = geometry[name];
            assert_eq!(rect[0], geometry["Capture"][0]);
            assert!(rect[2] <= geometry["Category sidebar"][2] + 1.);
            assert!(
                rect[3] <= geometry["Settings footer"][1],
                "{name} outside sidebar"
            );
        }
        for name in [
            "Apply settings",
            "Discard settings",
            "About",
            "Text alignment",
            "Color & opacity",
        ] {
            let rect = geometry[name];
            assert!(
                rect[0] >= 0. && rect[1] >= 0. && rect[2] <= 1424. && rect[3] <= 1000.,
                "{name}: {rect:?}"
            );
        }
        assert!(!view.settings.unwrap().dirty());
    }
    #[test]
    fn desktop_categories_keep_their_own_space_at_every_window_size() {
        for (width, height) in [(720., 520.), (1160., 684.), (1920., 1080.)] {
            for (category, _) in CATEGORIES {
                let (_, geometry) = render(width, height, category);
                let sidebar = geometry["Category sidebar"];
                let footer = geometry["Settings footer"];
                let form = geometry["Settings form"];
                assert!(sidebar[2] <= form[0] && sidebar[3] <= footer[1]);
                let mut bottom = sidebar[1];
                for (_, name) in CATEGORIES {
                    let row = geometry[name];
                    assert!(
                        row[1] >= bottom && row[3] <= footer[1],
                        "{category}: {name} {row:?}"
                    );
                    bottom = row[3];
                }
                if matches!(category, "editor" | "capture" | "tools") && width >= 1160. {
                    assert!(
                        form[2] < geometry["Preview frame"][0],
                        "{category} at {width}"
                    );
                }
            }
        }
    }
    #[test]
    fn footer_actions_stay_compact() {
        let (_, geometry) = render(1424., 1000., "tools");
        let apply = geometry["Apply settings"];
        assert!(apply[3] - apply[1] <= 36., "Apply is too tall: {apply:?}");
    }
    #[test]
    fn wide_forms_keep_values_within_reading_distance() {
        let (_, geometry) = render(2514., 1000., "limits");
        for name in [
            "Section analysis time budget",
            "Maximum section suggestions",
            "Maximum windows to inspect",
        ] {
            let rect = geometry[name];
            let label = geometry[&format!("{name} label")];
            assert!(
                rect[0] >= label[2]
                    && rect[0] - label[2] <= 14.
                    && label[1] < rect[3]
                    && label[3] > rect[1],
                "{name} is separated from its label: {rect:?}"
            );
            assert!(rect[2] - rect[0] <= 700.);
        }
    }

    #[test]
    fn paired_settings_groups_stack_on_narrow_windows() {
        for (category, left, right) in [
            ("capture", "General", "Selection"),
            ("editor", "Editing", "Selection handles"),
            #[cfg(not(windows))]
            ("save", "Files", "File storage"),
            ("notifications", "When copying", "When saving"),
            ("limits", "Easy section selection", "Capture and export"),
        ] {
            for width in [600., 1693., 2532.] {
                let (view, geometry) = render(width, 1000., category);
                let left = geometry[&format!("Settings section {left}")];
                let right = geometry[&format!("Settings section {right}")];
                if width >= 1693. {
                    assert!((left[1] - right[1]).abs() <= 1., "category {category}");
                    assert!(left[2] < right[0], "category {category}");
                } else {
                    assert!((left[0] - right[0]).abs() <= 1., "category {category}");
                    assert!(left[3] < right[1], "category {category}");
                }
                assert!(!view.settings.unwrap().dirty());
            }
        }
    }

    #[test]
    fn application_previews_stay_adjacent_to_paired_forms_on_wide_windows() {
        for (category, field) in [
            ("capture", "Dim outside selection"),
            ("editor", "Handle size"),
        ] {
            let (_, geometry) = render(2532., 1388., category);
            let gap = geometry["Preview frame"][0] - geometry[field][2];
            assert!((20. ..=80.).contains(&gap), "category {category}: {gap}");
        }
    }
    #[test]
    fn qr_has_no_profile_selector_and_preserves_the_annotation_profile() {
        for width in [720., 1424., 2532.] {
            let ctx = crate::ui_fonts::settings_context();
            let mut view = View::new();
            view.settings = Some(Settings::test_defaults());
            view.category = "tools";
            view.tool = fields::TOOLS
                .iter()
                .position(|(key, _)| *key == "qr")
                .unwrap();
            view.profile = 3;
            let before = view.settings.as_ref().unwrap().values.clone();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 1000.))),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
            let geometry: std::collections::BTreeMap<String, [f32; 4]> =
                ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
            assert!(
                !geometry.contains_key("Profile selector"),
                "QR exposes a profile at width {width}"
            );
            assert!(geometry.contains_key("Color & opacity"));
            let color = geometry["Color & opacity"];
            assert!(
                color[2] - color[0] <= 700.,
                "QR control is stretched across the workspace: {color:?}"
            );
            assert_eq!(view.profile, 3);
            assert_eq!(view.settings.as_ref().unwrap().values, before);
        }
    }

    #[test]
    fn grouped_arrow_controls_share_rows_and_use_the_space_next_to_the_preview() {
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "tools";
        view.tool = fields::TOOLS
            .iter()
            .position(|(key, _)| *key == "arrow")
            .unwrap();
        for _ in 0..3 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2532., 1388.))),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
        }
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        for (left, right) in [
            ("Stroke width", "End stroke width"),
            ("Head size", "End head size"),
        ] {
            assert!(
                (geometry[left][1] - geometry[right][1]).abs() < 1.,
                "{left} and {right} do not share a row"
            );
            assert!(geometry[left][2] < geometry[right][0]);
        }
        let gap = geometry["Preview frame"][0] - geometry["End stroke width"][2];
        assert!((20. ..=80.).contains(&gap), "form/preview gap is {gap}");
        assert!(geometry["Preview frame"][2] - geometry["Preview frame"][0] > 700.);
        assert!(!view.settings.unwrap().dirty());
    }

    #[test]
    fn profile_selector_aligns_with_tool_values() {
        let (_, geometry) = render(1424., 1000., "tools");
        let profile = geometry["Profile selector"];
        let field = geometry["Color & opacity"];
        assert!(
            (profile[2] - field[2]).abs() <= 1.,
            "profile {profile:?} does not align with tool fields {field:?}"
        );
    }
    #[test]
    fn minimum_window_keeps_navigation_and_actions_reachable() {
        let (_, geometry) = render(720., 520., "tools");
        for name in ["Apply settings", "Discard settings", "About", "Limits"] {
            let rect = geometry[name];
            assert!(
                rect[0] >= 0. && rect[1] >= 0. && rect[2] <= 720. && rect[3] <= 520.,
                "{name}: {rect:?}"
            );
        }
    }
    #[test]
    fn minimum_window_keeps_an_inline_preview_in_scrollable_content() {
        let (_, geometry) = render(720., 520., "tools");
        let frame = geometry
            .get("Preview frame")
            .expect("inline preview must reserve scrollable space");
        assert!(
            frame[3] - frame[1] >= 80.,
            "inline preview collapsed: {frame:?}"
        );
    }
    #[test]
    fn shortcut_capture_blocks_apply_and_conflict_replacement_is_one_undo_step() {
        use cookie_cutter_core::shortcuts::ShortcutAction;
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "shortcuts";
        let before = view.settings.as_ref().unwrap().values.clone();
        view.shortcuts.begin(ShortcutAction::Pencil, Some(0));
        assert!(view.capture_shortcut_key(0x73, egui::Modifiers::CTRL, true, false));
        let mut time = 0.;
        let mut frame = |view: &mut View, events| {
            time += 0.02;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1424., 1000.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
        };
        frame(
            &mut view,
            vec![egui::Event::Key {
                key: egui::Key::S,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
        );
        assert!(!view.busy(), "recorded Ctrl+S must not apply settings");
        assert_eq!(view.settings.as_ref().unwrap().values, before);
        assert!(!view.history.can_undo());
        frame(&mut view, vec![]);
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry["Replace shortcut conflicts"];
        let pos = Pos2::new((x0 + x1) / 2., (y0 + y1) / 2.);
        for pressed in [true, false] {
            frame(
                &mut view,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let after = view.settings.as_ref().unwrap().values.clone();
        assert_eq!(
            after["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![Value::String("Ctrl+S".into())])
        );
        assert_eq!(after["editor"]["shortcuts"]["save"], Value::Array(vec![]));
        assert!(!view.busy());
        view.history_step(false);
        assert_eq!(view.settings.as_ref().unwrap().values, before);
        assert!(
            !view.history.can_undo(),
            "collision resolution needs one history entry"
        );
        view.history_step(true);
        assert_eq!(view.settings.as_ref().unwrap().values, after);
    }
    #[test]
    fn dedicated_shortcuts_tab_exposes_enabled_actions_without_mutating_settings() {
        use cookie_cutter_core::shortcuts::ACTIONS;
        let (view, geometry) = render(1424., 1200., "shortcuts");
        for action in ACTIONS {
            if action.id() == "pin" {
                assert!(!geometry.contains_key("Shortcut action pin"));
                continue;
            }
            assert!(
                geometry.contains_key(&format!("Shortcut action {}", action.id())),
                "missing {}",
                action.id()
            );
        }
        assert!(!view.settings.unwrap().dirty());
    }
    #[test]
    fn tabs_start_with_their_first_group_without_a_second_title() {
        for (category, first) in [
            ("capture", "Settings section General"),
            ("editor", "Settings section Editing"),
            ("save", "Settings section Files"),
            ("notifications", "Settings section General"),
            ("limits", "Settings section Easy section selection"),
            ("shortcuts", "Shortcut section Editing"),
            ("rolling_pin", "Settings section Integration"),
            ("pantry", "Settings section Integration"),
        ] {
            let (_, geometry) = render(1424., 1000., category);
            assert_eq!(geometry[first][1], geometry["Settings form"][1], "{first}");
        }
    }

    #[test]
    fn opening_every_category_does_not_change_settings() {
        for (category, _) in CATEGORIES {
            let (view, _) = render(1424., 1000., category);
            assert!(
                !view.settings.unwrap().dirty(),
                "category {category} modified settings"
            );
        }
    }

    #[test]
    fn disabled_tools_remain_available_for_configuration() {
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "tools";
        view.settings.as_mut().unwrap().values["editor"]["disabled_tools"] = Value::Array(
            ["qr", "star", "text", "smart-censor", "strong-blur"]
                .map(|tool| Value::String(tool.into()))
                .to_vec(),
        );
        let before = view.settings.as_ref().unwrap().values.clone();
        for tool in 0..fields::TOOLS.len() {
            view.tool = tool;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1424., 1000.))),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
            assert_eq!(
                view.settings.as_ref().unwrap().values,
                before,
                "browsing {} changed its defaults",
                fields::TOOLS[tool].1
            );
        }
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        for tool in ["QR", "Star", "Text", "Smart censor", "Strong blur"] {
            assert!(
                geometry.contains_key(tool),
                "disabled {tool} must remain in settings"
            );
        }
    }

    #[test]
    fn committing_the_last_typed_digit_keeps_the_number_edit_in_one_undo_step() {
        let ctx = crate::ui_fonts::settings_context();
        let mut view = View::new();
        view.settings = Some(Settings::test_defaults());
        view.category = "tools";
        let original = view.settings.as_ref().unwrap().values.clone();
        let mut time = 0.;
        let mut frame = |view: &mut View, events: Vec<egui::Event>, modifiers| {
            time += if events
                .iter()
                .any(|event| matches!(event, egui::Event::Text(text) if text == "0"))
            {
                1.0
            } else {
                0.02
            };
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1424., 1000.))),
                    time: Some(time),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    view.show(ctx);
                },
            );
        };
        for _ in 0..3 {
            frame(&mut view, vec![], egui::Modifiers::NONE);
        }
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let size = geometry["Font size"];
        let pos = Pos2::new((size[0] + size[2]) / 2., (size[1] + size[3]) / 2.);
        for pressed in [true, false] {
            frame(
                &mut view,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                egui::Modifiers::NONE,
            );
        }
        frame(&mut view, vec![], egui::Modifiers::NONE);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(
            &mut view,
            vec![key(egui::Key::A, egui::Modifiers::CTRL)],
            egui::Modifiers::CTRL,
        );
        frame(
            &mut view,
            vec![egui::Event::Text("4".into())],
            egui::Modifiers::NONE,
        );
        assert_eq!(
            view.settings.as_ref().unwrap().values["tools"]["text"]["font_size"].as_float(),
            Some(4.)
        );
        frame(
            &mut view,
            vec![
                egui::Event::Text("0".into()),
                key(egui::Key::Enter, egui::Modifiers::NONE),
            ],
            egui::Modifiers::NONE,
        );
        assert_eq!(
            view.settings.as_ref().unwrap().values["tools"]["text"]["font_size"].as_float(),
            Some(40.)
        );
        view.history_step(false);
        assert_eq!(
            view.settings.as_ref().unwrap().values["tools"]["text"]["font_size"],
            original["tools"]["text"]["font_size"]
        );
        assert_eq!(view.settings.as_ref().unwrap().values, original);
        view.history_step(true);
        assert_eq!(
            view.settings.as_ref().unwrap().values["tools"]["text"]["font_size"].as_float(),
            Some(40.)
        );
    }
}
