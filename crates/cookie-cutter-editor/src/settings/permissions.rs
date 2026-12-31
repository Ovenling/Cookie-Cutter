//! Plain-language access choices, retaining the full non-executable octal mode.
use super::chrome;
use egui::{Color32, RichText, Vec2, text::LayoutJob};

const PRESETS: [(&str, &str, &str); 3] = [
    ("0600", "Only me", "You can read and write."),
    ("0640", "My group", "You can edit; your group can read."),
    ("0644", "Everyone", "You can edit; anyone can read."),
];

fn text(title: &str, description: &str, color: Color32, muted: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (content, size, color) in [
        (title.to_owned(), 14., color),
        (format!("\n{description}"), 14., muted),
    ] {
        job.append(
            &content,
            0.,
            egui::TextFormat {
                font_id: egui::FontId::proportional(size),
                color,
                ..Default::default()
            },
        );
    }
    job
}

pub(super) fn show(ui: &mut egui::Ui, mode: &mut String) {
    let title = ui.label("File permissions");
    crate::test_geometry::record(ui.ctx(), "File permissions", title.rect);
    ui.add_space(ovenling_ui::GAP_SM);
    ui.add(
        egui::Label::new(
            RichText::new("Who can read newly saved screenshots?")
                .size(ovenling_ui::BODY_SIZE)
                .color(ovenling_ui::muted(ui)),
        )
        .wrap(),
    );
    ui.add_space(ovenling_ui::GAP_LG);
    for (code, title, description) in PRESETS {
        let selected = mode == code;
        let response = ui
            .scope(|ui| {
                ui.spacing_mut().icon_width = 18.;
                ui.spacing_mut().icon_width_inner = 10.;
                ui.spacing_mut().icon_spacing = 12.;
                ui.visuals_mut().widgets.inactive.bg_fill = ovenling_ui::surface(ui, chrome::BODY);
                ui.visuals_mut().widgets.inactive.bg_stroke =
                    egui::Stroke::new(ovenling_ui::FOCUS_WIDTH, ovenling_ui::muted(ui));
                if selected {
                    let accent = ovenling_ui::surface(ui, chrome::ACCENT);
                    let widgets = &mut ui.visuals_mut().widgets;
                    for visual in [
                        &mut widgets.inactive,
                        &mut widgets.hovered,
                        &mut widgets.active,
                    ] {
                        visual.bg_stroke.color = accent;
                        visual.fg_stroke.color = accent;
                    }
                }
                let atoms = (
                    text(
                        title,
                        description,
                        ui.visuals().text_color(),
                        ovenling_ui::muted(ui),
                    ),
                    egui::Atom::grow(),
                    RichText::new(code)
                        .size(ovenling_ui::BODY_SIZE)
                        .monospace()
                        .color(ovenling_ui::muted(ui)),
                );
                ui.add_sized(
                    Vec2::new(ui.available_width(), 52.),
                    egui::RadioButton::new(selected, atoms),
                )
            })
            .inner;
        ovenling_ui::focus_ring(ui, &response);
        if response.clicked() {
            *mode = code.into();
        }
        crate::test_geometry::record(
            ui.ctx(),
            &format!("File permissions {title}"),
            response.rect,
        );
        if response.has_focus() {
            crate::test_geometry::record(
                ui.ctx(),
                &format!("Focused File permissions {title}"),
                response.rect,
            );
        }
        ui.add_space(ovenling_ui::GAP_MD);
    }
    ui.add_space(ovenling_ui::GAP_XS);
    let custom = !PRESETS.iter().any(|(code, _, _)| mode == code);
    let title = if custom {
        format!("Custom permissions · {mode}")
    } else {
        "Custom permissions".into()
    };
    let mut header_text = text(
        &title,
        "Set a custom permission mode (non-executable).",
        ui.visuals().text_color(),
        ovenling_ui::muted(ui),
    );
    // CollapsingHeader otherwise forces Extend, even in a narrow form column.
    header_text.wrap.max_width =
        (ui.available_width() - ui.spacing().indent - ui.spacing().button_padding.x).max(1.);
    let header_text = ui.fonts_mut(|fonts| fonts.layout_job(header_text));
    let header = egui::CollapsingHeader::new(header_text)
        .id_salt("file-permissions-custom")
        .default_open(custom)
        .icon(|ui, openness, response| {
            crate::icons::paint(
                ui.painter(),
                egui::Rect::from_center_size(
                    response.rect.center(),
                    Vec2::splat(ovenling_ui::TOOL_ICON_SIZE),
                ),
                if openness > 0.5 {
                    "Menu arrow"
                } else {
                    "Next code"
                },
                ui.style().interact(response).text_color(),
            );
        })
        .show(ui, |ui| {
            ui.add_space(ovenling_ui::GAP_SM);
            let name = ui.label("Octal mode");
            ui.add_space(ovenling_ui::GAP_XS);
            let input = ui.add_sized(
                Vec2::new(ui.available_width(), 44.),
                egui::TextEdit::singleline(mode)
                    .char_limit(4)
                    .margin(egui::Margin::symmetric(14, 8))
                    .vertical_align(egui::Align::Center),
            );
            let input = input.labelled_by(name.id);
            ovenling_ui::focus_ring(ui, &input);
            crate::test_geometry::record(ui.ctx(), "Custom file permissions", input.rect);
            ui.add_space(ovenling_ui::GAP_XS);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Use four octal digits without execute permissions, such as 0600 or 0664.",
                    )
                    .size(ovenling_ui::BODY_SIZE)
                    .color(ovenling_ui::muted(ui)),
                )
                .wrap(),
            );
        });
    crate::test_geometry::record(ui.ctx(), "Custom permissions", header.header_response.rect);
    ui.add_space(ovenling_ui::GAP_SM);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, mode: &mut String, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(480., 760.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| show(ui, mode));
            },
        );
    }

    #[test]
    fn browsing_preserves_custom_modes_and_preset_labels_are_clickable() {
        let ctx = crate::ui_fonts::settings_context();
        let mut mode = "0664".to_owned();
        frame(&ctx, &mut mode, vec![]);
        assert_eq!(mode, "0664");
        for (title, expected) in [
            ("Only me", "0600"),
            ("My group", "0640"),
            ("Everyone", "0644"),
        ] {
            let geometry: std::collections::BTreeMap<String, [f32; 4]> =
                ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
            let [x0, y0, x1, y1] = geometry[&format!("File permissions {title}")];
            let pos = egui::pos2((x0 + x1) / 2., (y0 + y1) / 2.);
            for pressed in [true, false] {
                frame(
                    &ctx,
                    &mut mode,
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
            assert_eq!(mode, expected);
        }
    }
}
