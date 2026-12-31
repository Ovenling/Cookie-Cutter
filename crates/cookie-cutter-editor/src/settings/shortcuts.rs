//! Desktop and in-editor shortcut overrides and raw-key recording.
use cookie_cutter_core::shortcuts::{ACTIONS, KeyChord, ShortcutAction, ShortcutBindings};
use toml::Value;

const GROUPS: &[&str] = &[
    "Editing",
    "Actions",
    "Tools",
    "Shapes",
    "Move selection",
    "Profiles",
    "QR controls",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Capture,
    Editor(ShortcutAction),
}

impl From<ShortcutAction> for Action {
    fn from(action: ShortcutAction) -> Self {
        Self::Editor(action)
    }
}

fn shortcut_hint(keys: &[KeyChord]) -> String {
    if keys.is_empty() {
        "Unbound".into()
    } else {
        keys.iter().map(chord_label).collect::<Vec<_>>().join(", ")
    }
}
impl Action {
    fn id(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Editor(action) => action.id(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Capture => "Capture screenshot",
            Self::Editor(action) => action.label(),
        }
    }

    fn set(self, values: &mut Value, chords: Vec<KeyChord>) {
        match self {
            Self::Capture => {
                values["global_shortcuts"]
                    .as_table_mut()
                    .unwrap()
                    .insert("capture".into(), chord_values(chords));
            }
            Self::Editor(action) => set_binding(values, action, chords),
        }
    }
}

pub(super) fn capture_chords(values: &Value, inherited: &[KeyChord]) -> Vec<KeyChord> {
    values["global_shortcuts"].get("capture").map_or_else(
        || inherited.to_vec(),
        |value| {
            value
                .clone()
                .try_into()
                .expect("validated capture shortcuts")
        },
    )
}

#[cfg(test)]
type CheckShortcut = fn(&KeyChord) -> Result<ovenling_hotkeys::ShortcutCheck, String>;

fn check_shortcut(key: &KeyChord) -> Result<ovenling_hotkeys::ShortcutCheck, String> {
    ovenling_hotkeys::ShortcutCheck::start("ing.ovenl.cookie_cutter", Action::Capture.label(), key)
}

#[derive(Default)]
pub struct Page {
    #[cfg(test)]
    check: Option<CheckShortcut>,
    capture: Option<Capture>,
    recording: Option<ovenling_hotkeys::Recording>,
    pub(super) applied_capture: Vec<KeyChord>,
    checking: Option<(KeyChord, ovenling_hotkeys::ShortcutCheck)>,
    proposal: Option<Proposal>,
    error: Option<String>,
    editor: Option<Action>,
    replacement: Option<usize>,
    anchor: Option<(egui::Rect, egui::LayerId)>,
    focus_editor: bool,
}

struct Capture {
    action: Action,
    chord: Option<KeyChord>,
}

struct Proposal {
    action: ShortcutAction,
    chords: Vec<KeyChord>,
    conflicts: Vec<ShortcutAction>,
}

impl Page {
    pub fn begin(&mut self, action: impl Into<Action>, index: Option<usize>) {
        let action = action.into();
        self.stop_recording();
        self.editor = Some(action);
        self.replacement = index;
        if action == Action::Capture {
            self.recording = ovenling_hotkeys::Recording::start();
        }
        self.capture = Some(Capture {
            action,
            chord: None,
        });
    }

    pub fn cancel(&mut self) {
        self.editor = None;
        self.anchor = None;
        self.focus_editor = false;
        self.stop_recording();
    }

    fn stop_recording(&mut self) {
        self.replacement = None;
        self.capture = None;
        self.recording = None;
        self.checking = None;
        self.proposal = None;
        self.error = None;
    }

    pub fn captures_keyboard(&self) -> bool {
        self.capture.is_some() || self.proposal.is_some() || self.checking.is_some()
    }

    pub fn recording_global(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|record| record.action == Action::Capture)
    }

    /// This runs before egui sees clipboard, text, Apply, or history shortcuts.
    pub fn capture_key(
        &mut self,
        keysym: u32,
        modifiers: egui::Modifiers,
        pressed: bool,
        repeat: bool,
    ) -> bool {
        if !self.captures_keyboard() {
            return false;
        }
        if self.proposal.is_some() {
            // The capture is complete; keyboard navigation must reach the
            // explicit confirmation controls while global commands stay blocked.
            return modifiers.ctrl
                || modifiers.alt
                || modifiers.mac_cmd
                || modifiers.command
                || !matches!(
                    keysym,
                    0xff09 | 0xfe20 | 0xff0d | 0xff8d | 0x20 | 0xff50..=0xff57
                );
        }
        // Consume Escape before egui can use it to dismiss the popup.
        if keysym == 0xff1b && pressed && !repeat {
            self.stop_recording();
            return true;
        }
        if let Some(capture) = &mut self.capture
            && capture.chord.is_none()
            && pressed
            && !repeat
        {
            capture.chord = KeyChord::from_keysym(
                keysym,
                modifiers.ctrl,
                modifiers.alt,
                modifiers.shift,
                modifiers.mac_cmd || (modifiers.command && !modifiers.ctrl),
            );
        }
        true
    }

    fn prepare(&mut self, values: &mut Value, inherited: Option<&[KeyChord]>) {
        if let Some((chord, check)) = self.checking.take() {
            match check.poll() {
                None => self.checking = Some((chord, check)),
                Some(Err(error)) => self.error = Some(error),
                Some(Ok(())) => {
                    if let Some(inherited) = inherited {
                        let chords = capture_chords(values, inherited);
                        Action::Capture.set(
                            values,
                            edited_chords(chords, self.replacement.take(), chord),
                        );
                    }
                }
            }
            return;
        }
        let Some(capture) = &mut self.capture else {
            return;
        };
        let Some(chord) = capture.chord.take() else {
            return;
        };
        let (action, index) = (capture.action, self.replacement.take());
        self.capture = None;
        self.recording = None;
        let Action::Editor(action) = action else {
            if let Some(inherited) = inherited {
                let chords = capture_chords(values, inherited);
                if let Some(existing) = chords.iter().position(|key| key == &chord) {
                    if Some(existing) != index {
                        self.error = Some(format!(
                            "{chord} is already assigned to Capture screenshot."
                        ));
                        self.replacement = index;
                    }
                } else if self.applied_capture.contains(&chord) {
                    // Still registered by our daemon until this draft is applied.
                    Action::Capture.set(values, edited_chords(chords, index, chord));
                } else {
                    self.replacement = index;
                    #[cfg(test)]
                    let check_shortcut = self.check.unwrap_or(check_shortcut);
                    match check_shortcut(&chord) {
                        Ok(check) => self.checking = Some((chord, check)),
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            return;
        };
        match bindings(values) {
            Ok(bindings) => self.propose(
                values,
                action,
                edited_chords(bindings.effective(action), index, chord),
            ),
            Err(error) => self.error = Some(error),
        }
    }

    fn propose(&mut self, values: &mut Value, action: ShortcutAction, chords: Vec<KeyChord>) {
        self.stop_recording();
        match bindings(values) {
            Ok(bindings) => {
                let conflicts = bindings.conflicts(action, &chords);
                if conflicts.is_empty() {
                    set_binding(values, action, chords);
                } else {
                    self.proposal = Some(Proposal {
                        action,
                        chords,
                        conflicts,
                    });
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn accept(&mut self, values: &mut Value) {
        if let Some(proposal) = self.proposal.take()
            && let Err(error) = replace_conflicts(values, proposal.action, proposal.chords)
        {
            self.error = Some(error);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, values: &mut Value, inherited: Option<&[KeyChord]>) {
        if inherited.is_none() && self.editor == Some(Action::Capture) {
            self.cancel();
        }
        if let Some(listener) = &mut self.recording {
            if !ui.input(|i| i.focused) {
                self.stop_recording();
            } else if let Some(error) = listener.poll() {
                self.capture = None;
                self.recording = None;
                self.error = Some(error);
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(32));
            }
        }
        self.prepare(values, inherited);
        if self.checking.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        }
        self.anchor = None;
        if self.editor != Some(Action::Capture)
            && let Some(error) = &self.error
        {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let current = match bindings(values) {
            Ok(bindings) => bindings,
            Err(error) => {
                ui.label(error);
                return;
            }
        };
        // Leave room for the anchored editor on wide windows, while keeping the
        // same single list and full-width rows on smaller windows.
        let available = ui.available_width();
        let width = if available >= 1200. {
            (available - 384.).min(960.)
        } else {
            available.min(960.)
        };
        ui.scope(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.;
            if let Some(inherited) = inherited {
                section_heading(ui, "Global shortcuts");
                ui.push_id("capture", |ui| {
                    let chords = capture_chords(values, inherited);
                    let enabled = values["global_shortcuts"].get("capture").is_some();
                    if ovenling_ui::reset_row(ui, enabled, &shortcut_hint(inherited), |ui| {
                        self.action_row(ui, &chords, Action::Capture)
                    })
                    .1
                    .clicked()
                    {
                        self.cancel();
                        values["global_shortcuts"]
                            .as_table_mut()
                            .unwrap()
                            .remove("capture");
                    }
                });
                ui.add_space(32.);
            }
            for &group in GROUPS {
                section_heading(ui, group);
                for &action in ACTIONS.iter().filter(|action| action.group() == group) {
                    if action == ShortcutAction::Pin && !pin_enabled(values) {
                        continue;
                    }
                    ui.push_id(action.id(), |ui| {
                        let chords = current.effective(action);
                        let default = ShortcutBindings::default().effective(action);
                        if ovenling_ui::reset_row(
                            ui,
                            chords != default,
                            &shortcut_hint(&default),
                            |ui| self.action_row(ui, &chords, Action::Editor(action)),
                        )
                        .1
                        .clicked()
                        {
                            self.cancel();
                            self.propose(values, action, default);
                        }
                    });
                }
                ui.add_space(32.);
            }
            let reset = ui
                .button(if inherited.is_some() {
                    "Restore editor shortcuts"
                } else {
                    "Restore all shortcuts"
                })
                .on_hover_text("Restore all built-in editor shortcuts.");
            crate::test_geometry::record(ui.ctx(), "Reset all shortcuts", reset.rect);
            if reset.clicked() {
                self.cancel();
                reset_all(values);
            }
        });
        // Scrolling the edited row away must not leave an invisible recorder
        // consuming keys. A pending conflict still owns its explicit modal.
        if self.editor.is_some() && self.anchor.is_none() && self.proposal.is_none() {
            self.cancel();
        }
    }

    fn action_row(&mut self, ui: &mut egui::Ui, chords: &[KeyChord], action: Action) {
        let width = ui.available_width();
        let start = ui.cursor().min;
        ui.spacing_mut().interact_size.y = 30.;
        let show_label = |ui: &mut egui::Ui| {
            let label = ui.add(
                egui::Label::new(egui::RichText::new(action.label()).size(ovenling_ui::BODY_SIZE))
                    .wrap(),
            );
            crate::test_geometry::record(
                ui.ctx(),
                &format!("Shortcut action {}", action.id()),
                label.rect,
            );
        };
        ui.add_space(ovenling_ui::GAP_XS);
        if width >= 440. {
            let label_width = (width * 0.46).min(420.);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.;
                ui.allocate_ui_with_layout(
                    egui::vec2(label_width, 30.),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(label_width);
                        show_label(ui);
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(width - label_width - 12., 30.),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.action_summary(ui, chords, action),
                );
            });
        } else {
            show_label(ui);
            ui.add_space(6.);
            self.action_summary(ui, chords, action);
        }
        let rect = egui::Rect::from_min_max(start, egui::pos2(start.x + width, ui.cursor().top()));
        let dirty = match action {
            Action::Capture => "global_shortcuts.capture".into(),
            Action::Editor(a) => format!("editor.shortcuts.{}", a.id()),
        };
        if super::view::changed(ui, &dirty, false) {
            ovenling_ui::dirty_dot(ui, rect.left_center() - egui::vec2(8., 0.));
        }
        ui.add_space(ovenling_ui::GAP_XS);
        ui.separator();
    }

    fn action_summary(&mut self, ui: &mut egui::Ui, chords: &[KeyChord], action: Action) {
        let active = self.editor == Some(action);
        let buttons = ui
            .horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::splat(8.);
                let mut button = |label: &str, name: String| {
                    let response = chord_box(ui, label, active);
                    crate::test_geometry::record(ui.ctx(), &name, response.rect);
                    if response
                        .on_hover_text(format!("Edit {} shortcuts", action.label()))
                        .clicked()
                    {
                        self.cancel();
                        if !active {
                            self.editor = Some(action);
                            self.focus_editor = true;
                        }
                    }
                };
                if chords.is_empty() {
                    button("Unbound", format!("Shortcut {} unbound", action.id()));
                }
                for (index, chord) in chords.iter().enumerate() {
                    button(
                        &chord_label(chord),
                        format!("Shortcut {} binding {index}", action.id()),
                    );
                }
            })
            .response;
        if self.editor == Some(action) && ui.is_rect_visible(buttons.rect) {
            self.anchor = Some((buttons.rect, buttons.layer_id));
        }
    }

    fn editor_contents(
        &mut self,
        ui: &mut egui::Ui,
        values: &mut Value,
        action: Action,
        inherited: Option<&[KeyChord]>,
    ) {
        ui.spacing_mut().item_spacing = egui::vec2(8., 0.);
        ui.spacing_mut().interact_size.y = 24.;
        ui.horizontal(|ui| {
            let (icon, _) = ui.allocate_exact_size(egui::Vec2::splat(21.), egui::Sense::hover());
            let symbol = if action == Action::Capture {
                "Capture"
            } else {
                "Shortcuts"
            };
            crate::icons::paint(
                ui.painter(),
                icon,
                symbol,
                ovenling_ui::surface(ui, super::chrome::ACCENT),
            );
            ui.label(
                egui::RichText::new(action.label())
                    .size(ovenling_ui::PAGE_SIZE)
                    .family(egui::FontFamily::Name("Settings heading".into())),
            );
        });
        ui.add_space(ovenling_ui::GAP_LG);
        let chords = match action {
            Action::Capture => capture_chords(values, inherited.unwrap_or_default()),
            Action::Editor(action) => bindings(values).unwrap_or_default().effective(action),
        };
        ui.spacing_mut().interact_size.y = 36.;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::splat(8.);
            if chords.is_empty() {
                ui.weak("No shortcuts assigned");
            }
            for (index, chord) in chords.iter().enumerate() {
                let selected = self.replacement == Some(index);
                let (edit, remove) = binding_chip(ui, action, index, chord, selected);
                if edit.clicked() {
                    self.stop_recording();
                    self.replacement = (!selected).then_some(index);
                }
                if remove.clicked() {
                    self.stop_recording();
                    let mut remaining = chords.clone();
                    remaining.remove(index);
                    action.set(values, remaining);
                }
            }
        });
        ui.add_space(ovenling_ui::GAP_LG);
        if let Some((chord, _)) = &self.checking {
            ui.label(format!("Checking {chord}…"));
        } else if self.capture.is_some() {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - 98., 40.),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 3.;
                        ui.colored_label(
                            ovenling_ui::surface(ui, super::chrome::ACCENT),
                            "Press a shortcut…",
                        );
                        ui.label(
                            egui::RichText::new("Press Esc to cancel.")
                                .size(ovenling_ui::BODY_SIZE)
                                .weak(),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cancel = ui.add_sized(egui::vec2(90., 40.), egui::Button::new("Cancel"));
                    crate::test_geometry::record(
                        ui.ctx(),
                        "Cancel shortcut recording",
                        cancel.rect,
                    );
                    if cancel.clicked() {
                        self.stop_recording();
                    }
                });
            });
        } else {
            let label = if self.replacement.is_some() {
                "Record replacement"
            } else {
                "Record shortcut"
            };
            let record = record_button(ui, label);
            crate::test_geometry::record(
                ui.ctx(),
                &format!("Record {} shortcut", action.id()),
                record.rect,
            );
            if self.focus_editor {
                record.request_focus();
            }
            if record.clicked() {
                self.begin(action, self.replacement);
            }
        }
        if action == Action::Capture
            && let Some(error) = &self.error
        {
            ui.add_space(10.);
            ui.add(
                egui::Label::new(egui::RichText::new(error).color(ui.visuals().error_fg_color))
                    .wrap(),
            );
        }
        ui.add_space(14.);
        ui.separator();
        ui.add_space(ovenling_ui::GAP_MD);
        ui.horizontal(|ui| {
            let unbind = secondary_action_button(ui, "Unbind");
            if unbind
                .on_hover_text("Remove all shortcuts for this action")
                .clicked()
            {
                self.stop_recording();
                action.set(values, vec![]);
            }
            let restore = secondary_action_button(ui, "Restore");
            let hint = if action == Action::Capture {
                "Use the inherited shortcuts"
            } else {
                "Use the default shortcuts"
            };
            if restore.on_hover_text(hint).clicked() {
                match action {
                    Action::Editor(action) => self.propose(
                        values,
                        action,
                        ShortcutBindings::default().effective(action),
                    ),
                    Action::Capture => {
                        self.stop_recording();
                        values["global_shortcuts"]
                            .as_table_mut()
                            .unwrap()
                            .remove("capture");
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                super::widgets::button_visuals(ui, true);
                let done = ui.add_sized(
                    egui::vec2(82., 38.),
                    egui::Button::new(egui::RichText::new("Done").color(super::chrome::BODY)),
                );
                crate::test_geometry::record(ui.ctx(), "Done editing shortcuts", done.rect);
                if done.clicked() {
                    ui.close();
                }
            });
        });
        self.focus_editor = false;
    }

    fn editor_popover(
        &mut self,
        ctx: &egui::Context,
        values: &mut Value,
        inherited: Option<&[KeyChord]>,
    ) {
        let (Some(action), Some((anchor, layer))) = (self.editor, self.anchor) else {
            return;
        };
        let width = 360_f32.min((ctx.content_rect().width() - 32.).max(160.));
        let mut open = true;
        let confirming = self.proposal.is_some();
        let frame = egui::Frame::popup(&ctx.style())
            .fill(ctx.style().visuals.panel_fill)
            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_gray(70)))
            .corner_radius(10)
            .inner_margin(20);
        let result = egui::Popup::new(
            egui::Id::new(("shortcut-editor", action.id())),
            ctx.clone(),
            // Align the title with the shortcut buttons.
            anchor.expand2(egui::vec2(0., 15.)),
            layer,
        )
        .align(egui::emath::RectAlign::RIGHT_START)
        .align_alternatives(&[
            egui::emath::RectAlign::LEFT_START,
            egui::emath::RectAlign::RIGHT,
            egui::emath::RectAlign::LEFT,
            egui::emath::RectAlign::BOTTOM_END,
            egui::emath::RectAlign::TOP_END,
        ])
        .gap(24.)
        .width(width)
        .frame(frame)
        .open_bool(&mut open)
        .close_behavior(if confirming {
            egui::PopupCloseBehavior::IgnoreClicks
        } else {
            egui::PopupCloseBehavior::CloseOnClickOutside
        })
        .show(|ui| {
            ui.set_width(width - 40.);
            // Areas start with a remembered/default height. Let this scroll area
            // grow to its content before imposing the window's height limit.
            ui.set_max_height((ctx.content_rect().height() - 100.).max(80.));
            egui::ScrollArea::vertical()
                .id_salt("shortcut-editor-scroll")
                .max_height((ctx.content_rect().height() - 100.).max(80.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add_enabled_ui(!confirming, |ui| {
                        self.editor_contents(ui, values, action, inherited)
                    });
                });
        });
        if let Some(result) = result {
            crate::test_geometry::record(ctx, "Shortcut editor popover", result.response.rect);
            paint_popover_pointer(ctx, result.response.layer_id, result.response.rect, anchor);
        }
        if !open && !confirming {
            self.cancel();
        }
    }

    pub fn dialog(
        &mut self,
        ctx: &egui::Context,
        values: &mut Value,
        inherited: Option<&[KeyChord]>,
    ) {
        self.editor_popover(ctx, values, inherited);
        let Some(proposal) = &self.proposal else {
            return;
        };
        let current = bindings(values).unwrap_or_default();
        let conflicts: Vec<_> = proposal
            .conflicts
            .iter()
            .map(|&owner| {
                let used: Vec<_> = current
                    .effective(owner)
                    .into_iter()
                    .filter(|chord| proposal.chords.contains(chord))
                    .collect();
                (owner, used)
            })
            .collect();
        let modal = super::dialogs::show(
            ctx,
            "shortcut-conflict",
            "Shortcut already in use",
            "Shortcuts",
            2,
            |ui| {
                for (index, (owner, used)) in conflicts.iter().enumerate() {
                    if index > 0 {
                        ui.add_space(20.);
                    }
                    let label = used.iter().map(chord_label).collect::<Vec<_>>().join(" / ");
                    let keycap = conflict_keycap(ui, label);
                    crate::test_geometry::record(
                        ui.ctx(),
                        &format!("Shortcut conflict {} keycap", owner.id()),
                        keycap.rect,
                    );
                    ui.add_space(ovenling_ui::GAP_LG);
                    let assignment = ui.add(
                        egui::Label::new(format!(
                            "{}  →  {}",
                            owner.label(),
                            proposal.action.label()
                        ))
                        .wrap(),
                    );
                    crate::test_geometry::record(
                        ui.ctx(),
                        &format!("Shortcut conflict {}", owner.id()),
                        assignment.rect,
                    );
                }
                ui.add_space(ovenling_ui::GAP_MD);
                let consequence = if conflicts.len() == 1 {
                    let (owner, used) = &conflicts[0];
                    format!(
                        "{} will lose {}.",
                        owner.label(),
                        if used.len() == 1 {
                            "this shortcut"
                        } else {
                            "these shortcuts"
                        }
                    )
                } else {
                    "These shortcuts will be removed from their current actions.".into()
                };
                super::dialogs::description(ui, &consequence);
            },
            |ui| {
                let cancel =
                    super::dialogs::button(ui, "Cancel", "Cancel shortcut conflicts", true, false);
                let replace =
                    super::dialogs::button(ui, "Replace", "Replace shortcut conflicts", true, true);
                (replace.clicked(), cancel.clicked())
            },
        );
        let (replace, cancel) = modal.inner;
        if replace {
            self.accept(values);
        } else if cancel {
            self.stop_recording();
        }
    }
}

fn section_heading(ui: &mut egui::Ui, group: &str) {
    let heading = super::widgets::heading(ui, group);
    crate::test_geometry::record(ui.ctx(), &format!("Shortcut section {group}"), heading);
}

fn chord_label(chord: &KeyChord) -> String {
    chord.to_string().split('+').collect::<Vec<_>>().join(" + ")
}

fn conflict_keycap(ui: &mut egui::Ui, label: String) -> egui::Response {
    let galley = ui.painter().layout(
        label,
        egui::FontId::new(24., egui::FontFamily::Name("Settings heading".into())),
        ui.visuals().text_color(),
        (ui.available_width() - 42.).max(1.),
    );
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - galley.size().x - 42.) / 2.).max(0.));
        egui::Frame::new()
            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_gray(76)))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(20, 10))
            .show(ui, |ui| ui.add(egui::Label::new(galley)))
            .response
    })
    .inner
}

fn chord_box(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    ovenling_ui::keycap(ui, label, selected)
}
// Keep each shortcut and its remove button together when a line wraps.
fn binding_chip(
    ui: &mut egui::Ui,
    action: Action,
    index: usize,
    chord: &KeyChord,
    replacing: bool,
) -> (egui::Response, egui::Response) {
    let label = chord_label(chord);
    let width = ui.max_rect().width();
    let font = egui::FontId::proportional(ovenling_ui::BODY_SIZE);
    let galley = ui.painter().layout(
        label.clone(),
        font,
        ui.visuals().text_color(),
        (width - 58.).max(32.),
    );
    let size = egui::vec2(galley.size().x + 58., (galley.size().y + 10.).max(30.));
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let id = ui.make_persistent_id((action.id(), index));
    let (key, close) = rect.split_left_right_at_x(rect.right() - 34.);
    let edit = ui.interact(key, id.with("edit"), egui::Sense::click());
    let remove = ui.interact(close, id.with("remove"), egui::Sense::click());
    edit.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label)
    });
    remove.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("Remove {label}"),
        )
    });
    let active = replacing || edit.hovered() || edit.has_focus();
    let color = if active {
        ovenling_ui::surface(ui, super::chrome::ACCENT)
    } else {
        ui.visuals().widgets.inactive.bg_stroke.color
    };
    let fill = if active {
        ovenling_ui::selected_fill(ui.visuals().dark_mode)
    } else {
        ui.visuals().widgets.inactive.bg_fill
    };
    let painter = ui.painter();
    painter.rect(rect, 7., fill, (1., color), egui::StrokeKind::Inside);
    painter.galley(
        key.center() - galley.size() * 0.5,
        galley,
        ui.visuals().text_color(),
    );
    painter.vline(close.left(), close.shrink(8.).y_range(), (1., color));
    let color = if remove.hovered() || remove.has_focus() {
        painter.rect_filled(
            close.shrink(4.),
            5.,
            ui.visuals().error_fg_color.gamma_multiply(0.15),
        );
        ui.visuals().error_fg_color
    } else {
        ovenling_ui::muted(ui)
    };
    crate::icons::paint(
        painter,
        egui::Rect::from_center_size(close.center(), egui::Vec2::splat(ovenling_ui::ICON_SIZE)),
        "Close",
        color,
    );
    crate::test_geometry::record(
        ui.ctx(),
        &format!("Edit {} binding {index}", action.id()),
        key,
    );
    crate::test_geometry::record(
        ui.ctx(),
        &format!("Remove {} binding {index}", action.id()),
        close,
    );
    ovenling_ui::focus_ring(ui, &edit);
    ovenling_ui::focus_ring(ui, &remove);
    (
        edit.on_hover_text(if replacing {
            "Deselect to add another shortcut"
        } else {
            "Select to replace this shortcut"
        }),
        remove.on_hover_text(format!("Remove {label}")),
    )
}

fn record_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ovenling_ui::record_button(ui, label)
}

fn secondary_action_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let icon = egui::Id::new("shortcut-secondary-action-icon");
    // Binding rows can disappear above these controls. Keep their keyboard
    // identity independent of the number of preceding auto-generated IDs.
    let id = ui.make_persistent_id(("shortcut-secondary-action", label));
    let result = ui
        .scope_builder(egui::UiBuilder::new().id(id), |ui| {
            super::widgets::button_visuals(ui, false);
            ui.spacing_mut().button_padding = egui::vec2(9., 5.);
            ui.spacing_mut().item_spacing.x = 6.;
            egui::Button::new((
                egui::Atom::custom(icon, egui::Vec2::splat(ovenling_ui::ICON_SIZE)),
                egui::RichText::new(label).size(ovenling_ui::BODY_SIZE),
            ))
            .min_size(egui::vec2(0., 38.))
            .atom_ui(ui)
        })
        .inner;
    if let Some(rect) = result.rect(icon) {
        crate::icons::paint(
            ui.painter(),
            rect,
            label,
            ui.style().interact(&result.response).text_color(),
        );
    }
    crate::test_geometry::record(ui.ctx(), label, result.response.rect);
    if result.response.has_focus() {
        crate::test_geometry::record(ui.ctx(), &format!("Focused {label}"), result.response.rect);
    }
    result.response
}

fn paint_popover_pointer(
    ctx: &egui::Context,
    layer: egui::LayerId,
    popup: egui::Rect,
    anchor: egui::Rect,
) {
    let (edge, direction) = if popup.left() >= anchor.right() + 12. {
        (popup.left(), -1.)
    } else if popup.right() <= anchor.left() - 12. {
        (popup.right(), 1.)
    } else {
        return;
    };
    let y = anchor
        .center()
        .y
        .clamp(popup.top() + 16., popup.bottom() - 16.);
    let points = vec![
        egui::pos2(edge, y - 10.),
        egui::pos2(edge + direction * 10., y),
        egui::pos2(edge, y + 10.),
    ];
    let painter = ctx.layer_painter(layer);
    painter.add(egui::Shape::convex_polygon(
        points.clone(),
        super::chrome::BODY,
        egui::Stroke::new(1.0_f32, egui::Color32::from_gray(70)),
    ));
    painter.line_segment(
        [points[0], points[2]],
        egui::Stroke::new(2.0_f32, super::chrome::BODY),
    );
}

fn pin_enabled(values: &Value) -> bool {
    values
        .get("rolling_pin")
        .and_then(|v| v.get("enable"))
        .and_then(Value::as_bool)
        == Some(true)
}
fn bindings(values: &Value) -> Result<ShortcutBindings, String> {
    values
        .get("editor")
        .and_then(|editor| editor.get("shortcuts"))
        .map_or_else(
            || Ok(ShortcutBindings::default()),
            |value| {
                value
                    .clone()
                    .try_into()
                    .map_err(|error: toml::de::Error| error.to_string())
            },
        )
        .map(|b| b.with_pin_enabled(pin_enabled(values)))
}

fn set_binding(values: &mut Value, action: ShortcutAction, chords: Vec<KeyChord>) {
    let Some(editor) = values.get_mut("editor").and_then(Value::as_table_mut) else {
        return;
    };
    let table = editor
        .entry("shortcuts")
        .or_insert_with(|| Value::Table(Default::default()));
    if let Some(table) = table.as_table_mut() {
        table.insert(action.id().into(), chord_values(chords));
    }
}

fn chord_values(chords: Vec<KeyChord>) -> Value {
    Value::Array(
        chords
            .into_iter()
            .map(|chord| Value::String(chord.to_string()))
            .collect(),
    )
}
fn replace_conflicts(
    values: &mut Value,
    action: ShortcutAction,
    chords: Vec<KeyChord>,
) -> Result<(), String> {
    let current = bindings(values)?;
    for owner in current.conflicts(action, &chords) {
        let remaining = current
            .effective(owner)
            .into_iter()
            .filter(|chord| !chords.contains(chord))
            .collect();
        // Even an empty list must override an inherited default.
        set_binding(values, owner, remaining);
    }
    set_binding(values, action, chords);
    Ok(())
}

fn reset_all(values: &mut Value) {
    let defaults = ShortcutBindings::default();
    for &action in ACTIONS {
        set_binding(values, action, defaults.effective(action));
    }
}

fn edited_chords(
    mut current: Vec<KeyChord>,
    index: Option<usize>,
    chord: KeyChord,
) -> Vec<KeyChord> {
    if let Some(index) = index.filter(|&index| index < current.len()) {
        current[index] = chord;
    } else {
        current.push(chord);
    }
    let mut result = Vec::with_capacity(current.len());
    for chord in current {
        if !result.contains(&chord) {
            result.push(chord);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Form {
        ctx: egui::Context,
        page: Page,
        values: Value,
        inherited: Option<Vec<KeyChord>>,
        size: egui::Vec2,
        time: f64,
    }

    impl Form {
        fn new(width: f32, height: f32) -> Self {
            Self {
                ctx: crate::ui_fonts::settings_context(),
                page: Page {
                    check: Some(|key| {
                        if key.to_string() == "F9" {
                            Err("F9 is reserved".into())
                        } else {
                            Ok(ovenling_hotkeys::ShortcutCheck::owned())
                        }
                    }),
                    ..Page::default()
                },
                values: values(),
                inherited: None,
                size: egui::vec2(width, height),
                time: 0.,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.time += 0.02;
            self.ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                    time: Some(self.time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        self.page
                            .show(ui, &mut self.values, self.inherited.as_deref())
                    });
                    self.page
                        .dialog(ctx, &mut self.values, self.inherited.as_deref());
                },
            )
        }

        fn bounds(&self, name: &str) -> egui::Rect {
            let geometry: std::collections::BTreeMap<String, [f32; 4]> = self
                .ctx
                .data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
            let &[x0, y0, x1, y1] = geometry
                .get(name)
                .unwrap_or_else(|| panic!("missing widget {name}"));
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        }

        fn click(&mut self, name: &str) {
            let pos = self.bounds(name).center();
            self.click_at(pos);
        }

        fn click_at(&mut self, pos: egui::Pos2) {
            for pressed in [true, false] {
                self.frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            self.frame(vec![]);
        }

        fn key(&mut self, key: egui::Key) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            self.frame(vec![]);
        }

        fn has_geometry(&self, name: &str) -> bool {
            self.ctx.data(|data| {
                data.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap()
                .contains_key(name)
            })
        }
    }

    #[test]
    fn global_shortcuts_only_appear_on_supported_desktops() {
        let mut form = Form::new(1424., 1000.);
        let before = form.values.clone();
        form.frame(vec![]);
        assert!(!form.has_geometry("Shortcut section Global shortcuts"));
        assert!(!form.has_geometry("Shortcut capture unbound"));
        form.inherited = Some(vec![]);
        form.frame(vec![]);
        assert!(
            form.bounds("Shortcut section Global shortcuts").bottom()
                < form.bounds("Shortcut section Editing").top()
        );
        assert_eq!(form.values, before);
    }

    #[test]
    fn global_recording_supports_replacement_alternatives_unbind_and_inheritance() {
        let mut form = Form::new(1424., 1000.);
        form.values["global_shortcuts"]
            .as_table_mut()
            .unwrap()
            .remove("capture");
        form.inherited = Some(chords(&["PrintScreen"]));
        form.page.applied_capture = chords(&["PrintScreen"]);
        let before = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut capture binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Edit capture binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Record capture shortcut");
        assert!(form.page.recording_global());
        assert!(form.page.capture_key(
            0x67,
            egui::Modifiers::CTRL | egui::Modifiers::ALT,
            true,
            false
        ));
        form.frame(vec![]);
        assert!(!form.page.recording_global());
        assert_eq!(
            form.values, before,
            "a pending check must not edit the draft"
        );
        form.frame(vec![]);
        assert_eq!(capture_chords(&form.values, &[]), chords(&["Ctrl+Alt+G"]));
        form.click("Record capture shortcut");
        assert!(
            form.page
                .capture_key(0xff61, egui::Modifiers::NONE, true, false)
        );
        form.frame(vec![]);
        assert_eq!(
            capture_chords(&form.values, &[]),
            chords(&["Ctrl+Alt+G", "PrintScreen"])
        );
        form.click("Remove capture binding 0");
        assert_eq!(capture_chords(&form.values, &[]), chords(&["PrintScreen"]));
        form.click("Unbind");
        assert_eq!(
            form.values["global_shortcuts"]["capture"],
            Value::Array(vec![])
        );
        form.click("Restore");
        assert_eq!(form.values, before);
        assert!(form.has_geometry("Edit capture binding 0"));
    }

    #[test]
    fn escape_cancels_recording_without_dismissing_the_popup_or_writing_overrides() {
        let mut form = Form::new(1280., 900.);
        form.values["global_shortcuts"]
            .as_table_mut()
            .unwrap()
            .remove("capture");
        form.inherited = Some(chords(&["PrintScreen"]));
        let original = form.values.clone();
        form.frame(vec![]);
        for (action, index) in [("capture", 0), ("delete", 1)] {
            form.click(&format!("Shortcut {action} binding {index}"));
            assert!(form.has_geometry("Shortcut editor popover"));
            assert!(!form.page.captures_keyboard());
            assert!(
                !form
                    .page
                    .capture_key(0x61, egui::Modifiers::NONE, true, false)
            );
            for replace in [false, true] {
                if replace {
                    form.click(&format!("Edit {action} binding {index}"));
                    assert!(!form.page.captures_keyboard());
                }
                form.click(&format!("Record {action} shortcut"));
                assert!(form.page.captures_keyboard());
                assert!(
                    form.page
                        .capture_key(0xff1b, egui::Modifiers::NONE, true, false)
                );
                form.frame(vec![]);
                assert!(!form.page.captures_keyboard());
                assert!(form.has_geometry(&format!("Record {action} shortcut")));
                assert_eq!(form.values, original);
            }
            form.key(egui::Key::Escape);
            assert!(!form.has_geometry("Shortcut editor popover"));
        }
    }

    #[test]
    fn a_global_conflict_or_cancel_keeps_the_previous_capture_shortcut() {
        let mut form = Form::new(1280., 900.);
        form.values["global_shortcuts"]
            .as_table_mut()
            .unwrap()
            .remove("capture");
        form.inherited = Some(chords(&["PrintScreen"]));
        let before = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut capture binding 0");
        form.click("Edit capture binding 0");
        form.click("Record capture shortcut");
        assert!(
            form.page
                .capture_key(0xffc6, egui::Modifiers::NONE, true, false)
        );
        form.frame(vec![]);
        assert_eq!(form.page.error.as_deref(), Some("F9 is reserved"));
        assert_eq!(form.values, before);
        assert_eq!(form.page.replacement, Some(0));
        form.click("Record capture shortcut");
        assert!(
            form.page
                .capture_key(0xffc9, egui::Modifiers::NONE, true, false)
        );
        form.frame(vec![]);
        assert!(form.page.checking.is_some());
        assert!(
            form.page
                .capture_key(0xff1b, egui::Modifiers::NONE, true, false)
        );
        form.frame(vec![]);
        assert!(form.page.checking.is_none());
        assert_eq!(form.values, before);
    }

    #[test]
    fn unbound_buttons_reopen_the_same_editor_and_can_be_bound_again() {
        let mut form = Form::new(1280., 900.);
        form.values["global_shortcuts"]
            .as_table_mut()
            .unwrap()
            .remove("capture");
        form.inherited = Some(chords(&["PrintScreen"]));
        form.frame(vec![]);
        for action in ["capture", "delete"] {
            form.click(&format!("Shortcut {action} binding 0"));
            form.click("Unbind");
            form.click("Done editing shortcuts");
            let empty = form.values.clone();
            form.click(&format!("Shortcut {action} unbound"));
            assert!(form.has_geometry("Shortcut editor popover"));
            assert!(!form.page.captures_keyboard());
            form.click(&format!("Record {action} shortcut"));
            assert!(
                form.page
                    .capture_key(0xff1b, egui::Modifiers::NONE, true, false)
            );
            form.frame(vec![]);
            assert_eq!(form.values, empty);
            form.click(&format!("Record {action} shortcut"));
            assert!(
                form.page
                    .capture_key(0xffc9, egui::Modifiers::NONE, true, false)
            );
            form.frame(vec![]);
            form.frame(vec![]);
            form.click("Done editing shortcuts");
            assert!(form.has_geometry(&format!("Shortcut {action} binding 0")));
            assert!(!form.has_geometry(&format!("Shortcut {action} unbound")));
        }
        assert_eq!(capture_chords(&form.values, &[]), chords(&["F12"]));
        assert_eq!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete),
            chords(&["F12"])
        );
    }

    #[test]
    fn recording_uses_the_full_row_and_cancelling_keeps_the_footer_and_bindings_stable() {
        let mut form = Form::new(1280., 900.);
        form.inherited = Some(vec![]);
        let original = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut capture unbound");
        assert!(!form.page.captures_keyboard());
        let done = form.bounds("Done editing shortcuts");
        let record = form.bounds("Record capture shortcut");
        assert!(!form.has_geometry("Type capture shortcut"));
        assert!(!form.has_geometry("Capture shortcut input"));
        assert_eq!(record.left(), form.bounds("Unbind").left());
        assert_eq!(record.right(), done.right());
        form.click("Record capture shortcut");
        assert!(form.page.recording_global());
        assert_eq!(form.bounds("Done editing shortcuts"), done);
        form.click("Cancel shortcut recording");
        assert!(!form.page.recording_global());
        assert_eq!(form.values, original);
    }

    #[test]
    fn capture_chips_wrap_as_units_and_leave_the_controls_clear() {
        let mut form = Form::new(720., 520.);
        form.inherited = Some(vec![]);
        Action::Capture.set(
            &mut form.values,
            chords(&["PrintScreen", "F8", "Ctrl+Alt+Shift+Super+AudioLowerVolume"]),
        );
        form.frame(vec![]);
        form.click("Shortcut capture binding 0");
        let popup = form.bounds("Shortcut editor popover");
        let mut chips = vec![];
        for index in 0..3 {
            let key = form.bounds(&format!("Edit capture binding {index}"));
            let remove = form.bounds(&format!("Remove capture binding {index}"));
            assert_eq!(key.right(), remove.left());
            assert_eq!(key.y_range(), remove.y_range());
            let chip = key.union(remove);
            assert!(popup.contains_rect(chip));
            assert!(chips.iter().all(|other| !chip.intersects(*other)));
            chips.push(chip);
        }
        assert!(chips[2].top() > chips[0].bottom());
        assert!(chips[2].bottom() < form.bounds("Record capture shortcut").top());
    }

    #[test]
    fn unbinding_keeps_focus_so_tab_reaches_restore_defaults() {
        let mut form = Form::new(1424., 1000.);
        form.frame(vec![]);
        form.click("Shortcut delete binding 0");
        for _ in 0..8 {
            form.key(egui::Key::Tab);
            if form.has_geometry("Focused Unbind") {
                break;
            }
        }
        assert!(form.has_geometry("Focused Unbind"));
        form.key(egui::Key::Space);
        assert!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete)
                .is_empty()
        );
        assert!(form.has_geometry("Focused Unbind"));
        form.key(egui::Key::Tab);
        assert!(form.has_geometry("Focused Restore"));
        form.key(egui::Key::Space);
        assert_eq!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete),
            chords(&["Delete", "Backspace"])
        );
    }

    #[test]
    fn overflowing_conflicts_can_be_inspected_with_keyboard_navigation() {
        let mut form = Form::new(720., 520.);
        form.page.propose(
            &mut form.values,
            ShortcutAction::CopySelection,
            chords(&[
                "Ctrl+V",
                "Ctrl+X",
                "Ctrl+S",
                "Delete",
                "Backspace",
                "R",
                "Left",
                "Right",
                "Esc",
            ]),
        );
        let before = form.values.clone();
        for _ in 0..4 {
            form.frame(vec![]);
        }
        for _ in 0..4 {
            form.key(egui::Key::Tab);
            if form.has_geometry("Focused Shortcut already in use contents") {
                break;
            }
        }
        assert!(form.has_geometry("Focused Shortcut already in use contents"));
        let viewport = form.bounds("Shortcut already in use contents");
        let last = form
            .page
            .proposal
            .as_ref()
            .unwrap()
            .conflicts
            .last()
            .unwrap()
            .id();
        let row = format!("Shortcut conflict {last}");
        let start = form.bounds(&row).top();
        assert!(start > viewport.bottom());
        form.key(egui::Key::PageDown);
        assert!(form.bounds(&row).top() < start);
        form.key(egui::Key::End);
        assert!(viewport.contains_rect(form.bounds(&row)));
        form.key(egui::Key::Home);
        assert!((form.bounds(&row).top() - start).abs() < 1.);
        assert_eq!(form.values, before);
        assert!(form.page.proposal.is_some());
        form.key(egui::Key::Tab);
        assert!(form.has_geometry("Focused Cancel shortcut conflicts"));
    }

    #[test]
    fn secondary_shortcut_actions_have_button_frames_and_visible_interaction_states() {
        fn face(
            output: &egui::FullOutput,
            bounds: egui::Rect,
        ) -> Option<(egui::Color32, egui::Stroke)> {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.center().distance(bounds.center()) < 0.5
                        && (rect.rect.width() - bounds.width()).abs() < 4.
                        && rect.fill.a() > 0
                        && rect.stroke.width > 0. =>
                {
                    Some((rect.fill, rect.stroke))
                }
                _ => None,
            })
        }
        for name in ["Unbind", "Restore"] {
            let mut form = Form::new(1424., 1000.);
            form.frame(vec![]);
            form.click("Shortcut delete binding 0");
            let bounds = form.bounds(name);
            let rest = face(
                &form.frame(vec![egui::Event::PointerMoved(egui::Pos2::ZERO)]),
                bounds,
            )
            .expect("secondary actions need a visible button face at rest");
            let hover = face(
                &form.frame(vec![egui::Event::PointerMoved(bounds.center())]),
                bounds,
            )
            .unwrap();
            assert_ne!(hover, rest, "{name}: hover must be visible");
            let active = face(
                &form.frame(vec![egui::Event::PointerButton {
                    pos: bounds.center(),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }]),
                bounds,
            )
            .unwrap();
            assert_ne!(active, hover, "{name}: pressing must be visible");
        }
    }

    #[test]
    fn secondary_shortcut_tooltips_do_not_repeat_the_button_label() {
        for name in ["Unbind", "Restore"] {
            let mut form = Form::new(1424., 1000.);
            form.frame(vec![]);
            form.click("Shortcut delete binding 0");
            let pos = form.bounds(name).center();
            form.frame(vec![egui::Event::PointerMoved(pos)]);
            let mut output = form.frame(vec![]);
            for _ in 0..100 {
                output = form.frame(vec![]);
            }
            let copies = output
                .shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text() == name)
                })
                .count();
            assert_eq!(
                copies, 1,
                "{name}: the button label must not be repeated in a tooltip"
            );
        }
    }

    #[test]
    fn conflict_dialog_centers_its_heading_and_keeps_actions_visible_with_many_conflicts() {
        for (width, height, keys) in [
            (1424., 1000., vec!["Ctrl+V"]),
            (
                720.,
                520.,
                vec![
                    "Ctrl+V",
                    "Ctrl+X",
                    "Ctrl+S",
                    "Delete",
                    "Backspace",
                    "R",
                    "Left",
                    "Right",
                    "Esc",
                ],
            ),
        ] {
            let mut form = Form::new(width, height);
            form.page.propose(
                &mut form.values,
                ShortcutAction::CopySelection,
                chords(&keys),
            );
            let before = form.values.clone();
            let mut output = form.frame(vec![]);
            for _ in 0..3 {
                output = form.frame(vec![]);
            }
            let cancel = form.bounds("Cancel shortcut conflicts");
            let replace = form.bounds("Replace shortcut conflicts");
            let title = output
                .shapes
                .into_iter()
                .find_map(|shape| match shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Shortcut already in use" => {
                        Some(text.galley.rect.translate(text.pos.to_vec2()))
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                (title.center().x - cancel.union(replace).center().x).abs() < 1.,
                "conflict heading must be centered over its actions"
            );
            assert!(cancel.left() < replace.left());
            if keys.len() == 1 {
                let keycap = form.bounds("Shortcut conflict paste keycap");
                assert!(
                    keycap.width() < form.bounds("Shortcut already in use dialog").width() / 2.
                );
                assert!((keycap.center().x - title.center().x).abs() < 1.);
            }
            for button in [cancel, replace] {
                assert_eq!(button.size(), egui::vec2(122., 44.));
                assert!(
                    egui::Rect::from_min_size(egui::Pos2::ZERO, form.size).contains_rect(button)
                );
            }
            assert_eq!(
                form.values, before,
                "opening a conflict must not change any binding"
            );
        }
    }

    #[test]
    fn popover_can_remove_alternatives_unbind_and_restore_without_browsing_writes() {
        let mut form = Form::new(1424., 1000.);
        let before = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut delete binding 0");
        assert_eq!(form.values, before);
        assert_eq!(
            form.page.editor,
            Some(Action::Editor(ShortcutAction::Delete))
        );
        let popup = form.bounds("Shortcut editor popover");
        assert!(
            popup
                .shrink(19.)
                .contains_rect(form.bounds("Done editing shortcuts")),
            "Done {:?} must fit inside popup {popup:?}",
            form.bounds("Done editing shortcuts")
        );
        let remove = form.bounds("Remove delete binding 0");
        let edit = form.bounds("Edit delete binding 0");
        assert_eq!(edit.right(), remove.left());
        assert_eq!(edit.y_range(), remove.y_range());
        assert!(!remove.intersects(form.bounds("Edit delete binding 1")));
        form.bounds("Edit delete binding 1");
        form.click("Remove delete binding 0");
        assert_eq!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete),
            chords(&["Backspace"])
        );
        form.click("Unbind");
        assert_eq!(
            form.values["editor"]["shortcuts"]["delete"],
            Value::Array(vec![])
        );
        form.click("Restore");
        assert_eq!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete),
            chords(&["Delete", "Backspace"])
        );
        form.click("Done editing shortcuts");
        assert!(form.page.editor.is_none());
        assert!(!form.page.captures_keyboard());
    }

    #[test]
    fn explicit_replacement_and_conflict_cancel_return_to_the_editor() {
        let mut form = Form::new(1424., 1000.);
        form.frame(vec![]);
        form.click("Shortcut delete binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Edit delete binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Record delete shortcut");
        assert!(form.page.captures_keyboard());
        assert!(
            form.page
                .capture_key(0x73, egui::Modifiers::CTRL, true, false)
        );
        form.frame(vec![]);
        assert!(form.page.proposal.is_some());
        form.frame(vec![]);
        form.click("Cancel shortcut conflicts");
        assert!(!form.page.captures_keyboard());
        assert_eq!(
            form.page.editor,
            Some(Action::Editor(ShortcutAction::Delete))
        );
        form.click("Record delete shortcut");
        assert!(
            form.page
                .capture_key(0xffc9, egui::Modifiers::NONE, true, false)
        );
        form.frame(vec![]);
        assert_eq!(
            bindings(&form.values)
                .unwrap()
                .effective(ShortcutAction::Delete),
            chords(&["Delete", "Backspace", "F12"])
        );
        assert_eq!(
            form.page.editor,
            Some(Action::Editor(ShortcutAction::Delete))
        );
    }

    #[test]
    fn editor_dismissal_cancels_recording_and_switching_actions_needs_one_click() {
        let mut form = Form::new(1424., 1000.);
        let before = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut delete binding 0");
        form.click("Shortcut undo binding 0");
        assert_eq!(form.page.editor, Some(Action::Editor(ShortcutAction::Undo)));
        form.click("Record undo shortcut");
        form.click_at(egui::pos2(20., 20.));
        assert!(form.page.editor.is_none());
        assert!(!form.page.captures_keyboard());
        assert_eq!(form.values, before);
        form.click("Shortcut delete binding 0");
        form.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(form.page.editor.is_none());
    }

    #[test]
    fn hiding_the_edited_row_ends_recording_without_changing_bindings() {
        let mut form = Form::new(1424., 1000.);
        let before = form.values.clone();
        form.frame(vec![]);
        form.click("Shortcut delete binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Edit delete binding 0");
        assert!(!form.page.captures_keyboard());
        form.click("Record delete shortcut");
        assert!(form.page.captures_keyboard());
        form.size.y = 100.;
        form.frame(vec![]);
        assert!(form.page.editor.is_none());
        assert!(!form.page.captures_keyboard());
        assert_eq!(form.values, before);
    }

    #[test]
    fn popover_fits_short_narrow_windows_and_complete_chords_are_readable() {
        for (width, height) in [(720., 520.), (440., 300.), (1424., 1000.)] {
            let mut form = Form::new(width, height);
            form.frame(vec![]);
            form.click("Shortcut copy_selection binding 0");
            let popup = form.bounds("Shortcut editor popover");
            assert!(
                popup.left() >= 0.
                    && popup.right() <= width
                    && popup.top() >= 0.
                    && popup.bottom() <= height,
                "{popup:?} overflows {width}×{height}"
            );
        }
        assert_eq!(
            chord_label(&"Ctrl+Shift+C".parse().unwrap()),
            "Ctrl + Shift + C"
        );
        assert_eq!(chord_label(&"Ctrl+Plus".parse().unwrap()), "Ctrl + Plus");
    }

    fn action_layout(
        width: f32,
        custom: Option<Vec<KeyChord>>,
    ) -> (f32, std::collections::BTreeMap<String, [f32; 4]>) {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| {
            style
                .text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(16.));
            style
                .text_styles
                .insert(egui::TextStyle::Button, egui::FontId::proportional(16.));
            style.spacing.interact_size.y = 40.;
            style.spacing.button_padding = egui::vec2(10., 6.);
        });
        let mut values = values();
        if let Some(chords) = custom {
            set_binding(&mut values, ShortcutAction::Pencil, chords);
        }
        let before = values.clone();
        let current = bindings(&values).unwrap();
        let mut page = Page::default();
        let mut height = 0.;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 1200.),
                )),
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default()
                    .frame(egui::Frame::new())
                    .show(ctx, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        let top = ui.cursor().top();
                        page.action_row(
                            ui,
                            &current.effective(ShortcutAction::Pencil),
                            Action::Editor(ShortcutAction::Pencil),
                        );
                        height = ui.cursor().top() - top;
                    });
            },
        );
        assert_eq!(values, before);
        (
            height,
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap()),
        )
    }

    #[test]
    fn resting_rows_only_show_the_shortcut_buttons() {
        for width in [440., 640., 900., 360.] {
            let (height, geometry) = action_layout(width, None);
            let label = geometry["Shortcut action pencil"];
            let binding = geometry["Shortcut pencil binding 0"];
            if width >= 440. {
                assert!(
                    (binding[0] - ((width * 0.46).min(420.) + 12.)).abs() < 0.1,
                    "bindings must align to the common control column"
                );
                assert!(
                    label[2] < binding[0],
                    "wide action label must share its row with controls"
                );
                assert!(
                    height <= 60.,
                    "wide action is {height}px tall at width {width}"
                );
            } else {
                assert!(label[3] <= binding[1]);
                assert!(height <= 88., "narrow action is {height}px tall");
            }
            assert!(binding[3] - binding[1] >= 30.);
            assert!(!geometry.contains_key("Edit pencil shortcuts"));
            let (_, empty) = action_layout(width, Some(vec![]));
            let unbound = empty["Shortcut pencil unbound"];
            assert_eq!(unbound[0], binding[0]);
            assert_eq!(unbound[3] - unbound[1], binding[3] - binding[1]);
            for name in [
                "Add pencil shortcut",
                "Clear pencil shortcuts",
                "Reset pencil shortcuts",
                "Remove pencil binding 0",
            ] {
                assert!(
                    !geometry.contains_key(name),
                    "{name} belongs inside the editor popover"
                );
            }
        }
    }

    #[test]
    fn long_multiple_chords_wrap_inside_the_control_column_without_overlap() {
        for width in [300., 440., 640.] {
            let custom = chords(&[
                "Ctrl+Alt+Shift+Super+AudioLowerVolume",
                "Ctrl+Alt+Shift+Super+F35",
                "Ctrl+Alt+Shift+Super+PageDown",
            ]);
            let (_, geometry) = action_layout(width, Some(custom));
            let controls: Vec<_> = geometry
                .iter()
                .filter(|(name, _)| name.starts_with("Shortcut pencil binding"))
                .collect();
            for (index, (name, rect)) in controls.iter().enumerate() {
                assert!(
                    rect[0] >= 0. && rect[2] <= width + 0.01,
                    "{name} overflows width {width}: {rect:?}"
                );
                assert!(rect[3] - rect[1] >= 30.);
                let bounds = egui::Rect::from_min_max(
                    egui::pos2(rect[0], rect[1]),
                    egui::pos2(rect[2], rect[3]),
                );
                for (other, rect) in &controls[index + 1..] {
                    let other_bounds = egui::Rect::from_min_max(
                        egui::pos2(rect[0], rect[1]),
                        egui::pos2(rect[2], rect[3]),
                    );
                    assert!(
                        !bounds.shrink(0.1).intersects(other_bounds.shrink(0.1)),
                        "{name} overlaps {other}"
                    );
                }
            }
        }
    }

    fn values() -> Value {
        Value::try_from(cookie_cutter_core::Config::default()).unwrap()
    }

    fn chords(source: &[&str]) -> Vec<KeyChord> {
        source.iter().map(|value| value.parse().unwrap()).collect()
    }

    #[test]
    fn clearing_an_inherited_action_records_an_explicit_empty_override() {
        let mut values = values();
        set_binding(&mut values, ShortcutAction::Pencil, vec![]);
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![])
        );
        assert!(
            bindings(&values)
                .unwrap()
                .effective(ShortcutAction::Pencil)
                .is_empty()
        );
        assert!(values["editor"]["shortcuts"].get("save").is_none());
    }

    #[test]
    fn collision_replacement_unbinds_the_previous_owner_and_preserves_other_keys() {
        let mut values = values();
        set_binding(
            &mut values,
            ShortcutAction::Save,
            chords(&["F12", "Ctrl+S"]),
        );
        replace_conflicts(&mut values, ShortcutAction::Pencil, chords(&["Ctrl+S"])).unwrap();
        assert_eq!(
            values["editor"]["shortcuts"]["save"],
            Value::Array(vec![Value::String("F12".into())])
        );
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![Value::String("Ctrl+S".into())])
        );
        replace_conflicts(&mut values, ShortcutAction::Brush, chords(&["Ctrl+S"])).unwrap();
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![])
        );
        assert_eq!(
            bindings(&values).unwrap().effective(ShortcutAction::Pencil),
            vec![]
        );
        bindings(&values).unwrap().validate().unwrap();
    }

    #[test]
    fn context_specific_bindings_are_preserved_when_they_do_not_conflict() {
        let mut values = values();
        replace_conflicts(&mut values, ShortcutAction::MoveRight, chords(&["Left"])).unwrap();
        assert_eq!(
            values["editor"]["shortcuts"]["move_left"],
            Value::Array(vec![])
        );
        assert!(values["editor"]["shortcuts"].get("qr_previous").is_none());
        assert_eq!(
            bindings(&values)
                .unwrap()
                .effective(ShortcutAction::QrPrevious),
            chords(&["Left"])
        );
    }

    #[test]
    fn reset_all_writes_built_in_defaults_over_custom_overrides() {
        let mut values = values();
        set_binding(&mut values, ShortcutAction::Pencil, chords(&["F12"]));
        reset_all(&mut values);
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![Value::String("P".into())])
        );
        assert_eq!(
            values["editor"]["shortcuts"].as_table().unwrap().len(),
            ACTIONS.len()
        );
        bindings(&values).unwrap().validate().unwrap();
    }

    #[test]
    fn replacing_a_binding_keeps_its_position_and_deduplicates_the_action() {
        assert_eq!(
            edited_chords(
                chords(&["Enter", "Ctrl+Enter"]),
                Some(1),
                "F12".parse().unwrap()
            ),
            chords(&["Enter", "F12"])
        );
        assert_eq!(
            edited_chords(
                chords(&["Enter", "Ctrl+Enter"]),
                Some(0),
                "Ctrl+Enter".parse().unwrap()
            ),
            chords(&["Ctrl+Enter"])
        );
        assert_eq!(
            edited_chords(chords(&["Enter"]), None, "F12".parse().unwrap()),
            chords(&["Enter", "F12"])
        );
    }

    #[test]
    fn recording_consumes_modifiers_releases_and_repeats_without_binding_them() {
        let mut page = Page::default();
        assert!(!page.capture_key(0x61, egui::Modifiers::NONE, true, false));
        page.begin(ShortcutAction::Pencil, None);
        for (key, pressed, repeat) in [
            (0xffe1, true, false),
            (0x61, false, false),
            (0x61, true, true),
        ] {
            assert!(page.capture_key(key, egui::Modifiers::NONE, pressed, repeat));
            assert!(page.capture.as_ref().unwrap().chord.is_none());
        }
    }

    #[test]
    fn recording_accepts_settings_command_chords() {
        for (key, modifiers, expected) in [
            (0x73, egui::Modifiers::CTRL, "Ctrl+S"),
            (0x63, egui::Modifiers::CTRL, "Ctrl+C"),
            (0x7a, egui::Modifiers::CTRL, "Ctrl+Z"),
        ] {
            let mut page = Page::default();
            page.begin(ShortcutAction::Pencil, Some(0));
            assert!(page.capture_key(key, modifiers, true, false));
            let capture = page.capture.as_ref().unwrap();
            assert_eq!(capture.action, Action::Editor(ShortcutAction::Pencil));
            assert_eq!(page.replacement, Some(0));
            assert_eq!(capture.chord.as_ref().unwrap().to_string(), expected);
        }
    }

    #[test]
    fn recording_keeps_super_distinct_from_eguis_ctrl_command_modifier() {
        let mut page = Page::default();
        page.begin(ShortcutAction::Pencil, None);
        let modifiers = egui::Modifiers {
            ctrl: true,
            mac_cmd: true,
            command: true,
            ..egui::Modifiers::NONE
        };
        assert!(page.capture_key(0xffc9, modifiers, true, false));
        assert_eq!(
            page.capture
                .as_ref()
                .unwrap()
                .chord
                .as_ref()
                .unwrap()
                .to_string(),
            "Ctrl+Super+F12"
        );
    }

    #[test]
    fn a_conflicting_capture_changes_nothing_until_replace_is_confirmed() {
        let mut values = values();
        let before = values.clone();
        let mut page = Page::default();
        page.begin(ShortcutAction::Pencil, Some(0));
        page.capture_key(0x73, egui::Modifiers::CTRL, true, false);
        page.prepare(&mut values, None);
        assert_eq!(values, before);
        assert!(page.captures_keyboard());
        assert_eq!(
            page.proposal.as_ref().unwrap().conflicts,
            vec![ShortcutAction::Save]
        );
        page.cancel();
        assert_eq!(values, before);
        page.begin(ShortcutAction::Pencil, Some(0));
        page.capture_key(0x73, egui::Modifiers::CTRL, true, false);
        page.prepare(&mut values, None);
        page.accept(&mut values);
        assert!(!page.captures_keyboard());
        assert_eq!(values["editor"]["shortcuts"]["save"], Value::Array(vec![]));
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            Value::Array(vec![Value::String("Ctrl+S".into())])
        );
    }

    #[test]
    fn replacing_a_shared_shortcut_clears_every_context_owner() {
        let mut values = values();
        replace_conflicts(&mut values, ShortcutAction::Qr, chords(&["Esc"])).unwrap();
        for action in ["close", "qr_exit"] {
            assert_eq!(values["editor"]["shortcuts"][action], Value::Array(vec![]));
        }
        bindings(&values).unwrap().validate().unwrap();
    }

    #[test]
    fn conflict_dialog_allows_keyboard_controls_but_blocks_settings_commands() {
        let mut values = values();
        let mut page = Page::default();
        page.begin(ShortcutAction::Pencil, Some(0));
        page.capture_key(0x73, egui::Modifiers::CTRL, true, false);
        page.prepare(&mut values, None);
        for key in [
            0xff09, 0xfe20, 0xff0d, 0xff8d, 0x20, 0xff50, 0xff51, 0xff52, 0xff53, 0xff54, 0xff55,
            0xff56, 0xff57,
        ] {
            assert!(!page.capture_key(key, egui::Modifiers::NONE, true, false));
        }
        assert!(page.capture_key(0x73, egui::Modifiers::CTRL, true, false));
        assert!(page.capture_key(0x7a, egui::Modifiers::CTRL, true, false));
        assert!(page.captures_keyboard());
    }

    #[test]
    fn every_shortcut_action_has_exactly_one_settings_group() {
        for action in ACTIONS {
            assert_eq!(
                GROUPS
                    .iter()
                    .filter(|&&group| group == action.group())
                    .count(),
                1,
                "missing {}",
                action.id()
            );
        }
    }
}
