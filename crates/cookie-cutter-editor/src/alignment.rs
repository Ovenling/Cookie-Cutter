//! Shared nine-position text alignment picker.
use cookie_cutter_core::{TextAlignment, config::VerticalAlignment};
use egui::{Color32, Pos2, Rect, Vec2};

fn alignment_label(horizontal: TextAlignment, vertical: VerticalAlignment) -> String {
    let vertical = match vertical {
        VerticalAlignment::Top => "Top",
        VerticalAlignment::Middle => "Middle",
        VerticalAlignment::Bottom => "Bottom",
    };
    let horizontal = match horizontal {
        TextAlignment::Left => "left",
        TextAlignment::Center => "center",
        TextAlignment::Right => "right",
    };
    format!("{vertical} {horizontal}")
}

fn alignment_icon(horizontal: TextAlignment) -> &'static str {
    match horizontal {
        TextAlignment::Left => "Align text left",
        TextAlignment::Center => "Align text center",
        TextAlignment::Right => "Align text right",
    }
}

pub fn show(ui: &mut egui::Ui, horizontal: &mut TextAlignment, vertical: &mut VerticalAlignment) {
    show_sized(ui, horizontal, vertical, 0., Vec2::new(84., 68.), true);
}

pub fn show_sized(
    ui: &mut egui::Ui,
    horizontal: &mut TextAlignment,
    vertical: &mut VerticalAlignment,
    width: f32,
    cell_size: Vec2,
    caption: bool,
) {
    let label = alignment_label(*horizontal, *vertical);
    let icon_id = egui::Id::new("text-alignment-icon");
    let chevron_id = egui::Id::new("text-alignment-chevron");
    let result = if width > 0. {
        let body_id = egui::Id::new("text-alignment-body");
        let result = egui::Button::new(egui::Atom::custom(body_id, Vec2::ZERO))
            .min_size(Vec2::new(width, ui.spacing().interact_size.y))
            .atom_ui(ui);
        {
            let rect = result.response.rect;
            let color = ui.visuals().text_color();
            crate::icons::paint(
                ui.painter(),
                Rect::from_center_size(
                    Pos2::new(rect.left() + 30., rect.center().y),
                    Vec2::splat(24.),
                ),
                "Alignment",
                color,
            );
            ui.painter().text(
                Pos2::new(rect.left() + 66., rect.center().y),
                egui::Align2::LEFT_CENTER,
                &label,
                egui::FontId::proportional(16.),
                color,
            );
            crate::icons::paint(
                ui.painter(),
                Rect::from_center_size(
                    Pos2::new(rect.right() - 21., rect.center().y),
                    Vec2::splat(12.),
                ),
                "Menu arrow",
                color,
            );
        }
        result
    } else {
        let result = egui::Button::new((
            egui::Atom::custom(icon_id, Vec2::splat(18.)),
            label.as_str(),
            egui::Atom::custom(chevron_id, Vec2::splat(12.)),
        ))
        .atom_ui(ui);
        let color = ui.style().interact(&result.response).text_color();
        if let Some(rect) = result.rect(icon_id) {
            crate::icons::paint(ui.painter(), rect, alignment_icon(*horizontal), color);
        }
        if let Some(rect) = result.rect(chevron_id) {
            crate::icons::paint(ui.painter(), rect, "Menu arrow", color);
        }
        result
    };
    let response = result.response.on_hover_text("Text alignment");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("Text alignment: {label}"),
        )
    });
    crate::test_geometry::record(ui.ctx(), "Text alignment", response.rect);
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            egui::Grid::new("text-alignment-grid")
                .spacing(Vec2::splat(6.))
                .show(ui, |ui| {
                    for v in [
                        VerticalAlignment::Top,
                        VerticalAlignment::Middle,
                        VerticalAlignment::Bottom,
                    ] {
                        for h in [
                            TextAlignment::Left,
                            TextAlignment::Center,
                            TextAlignment::Right,
                        ] {
                            let label = alignment_label(h, v);
                            let selected = *horizontal == h && *vertical == v;
                            let preview_id = egui::Id::new(("alignment-preview", &label));
                            let mut button = egui::Button::selectable(
                                selected,
                                egui::Atom::custom(preview_id, cell_size),
                            );
                            if cell_size.x > 90. {
                                button = button.frame(true).stroke(egui::Stroke::new(
                                    1.0_f32,
                                    if selected {
                                        Color32::from_rgb(52, 216, 234)
                                    } else {
                                        Color32::from_gray(76)
                                    },
                                ));
                            }
                            let result = button.atom_ui(ui);
                            if cell_size.x > 90. {
                                ui.painter().rect_stroke(
                                    result.response.rect,
                                    4.,
                                    egui::Stroke::new(
                                        1.0_f32,
                                        if selected {
                                            Color32::from_rgb(52, 216, 234)
                                        } else {
                                            Color32::from_gray(58)
                                        },
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if let Some(rect) = result.rect(preview_id) {
                                let color = ui
                                    .style()
                                    .interact_selectable(&result.response, selected)
                                    .text_color();
                                let box_rect = Rect::from_center_size(
                                    Pos2::new(
                                        rect.center().x,
                                        rect.top() + if cell_size.x > 90. { 28. } else { 23. },
                                    ),
                                    if cell_size.x > 90. {
                                        Vec2::new(72., 44.)
                                    } else {
                                        Vec2::new(58., 38.)
                                    },
                                );
                                ui.painter().rect_stroke(
                                    box_rect,
                                    2.,
                                    egui::Stroke::new(1.0_f32, color.gamma_multiply(0.6)),
                                    egui::StrokeKind::Inside,
                                );
                                let x = match h {
                                    TextAlignment::Left => box_rect.left() + 13.,
                                    TextAlignment::Center => box_rect.center().x,
                                    TextAlignment::Right => box_rect.right() - 13.,
                                };
                                let y = match v {
                                    VerticalAlignment::Top => box_rect.top() + 12.,
                                    VerticalAlignment::Middle => box_rect.center().y,
                                    VerticalAlignment::Bottom => box_rect.bottom() - 12.,
                                };
                                crate::icons::paint(
                                    ui.painter(),
                                    Rect::from_center_size(Pos2::new(x, y), Vec2::splat(18.)),
                                    alignment_icon(h),
                                    if selected {
                                        Color32::from_rgb(52, 216, 234)
                                    } else {
                                        color
                                    },
                                );
                                ui.painter().text(
                                    Pos2::new(rect.center().x, rect.bottom() - 10.),
                                    egui::Align2::CENTER_CENTER,
                                    &label,
                                    egui::FontId::proportional(if cell_size.x > 90. {
                                        14.
                                    } else {
                                        12.
                                    }),
                                    color,
                                );
                            }
                            result.response.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    ui.is_enabled(),
                                    selected,
                                    &label,
                                )
                            });
                            crate::test_geometry::record(
                                ui.ctx(),
                                &format!("Alignment {label}"),
                                result.response.rect,
                            );
                            if result.response.clicked() {
                                *horizontal = h;
                                *vertical = v;
                                ui.close();
                            }
                        }
                        ui.end_row();
                    }
                });
            if caption {
                ui.separator();
                ui.vertical_centered(|ui| {
                    ui.label(alignment_label(*horizontal, *vertical));
                });
            }
        });
    if width == 0. {
        ui.add_space(8.);
    }
}
