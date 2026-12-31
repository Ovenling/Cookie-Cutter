//! The compact, draggable tool ribbon.
use egui::{Align2, Color32, FontId, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};

pub const ACCENT: Color32 = Color32::from_rgb(52, 216, 234);
const TEXT: Color32 = Color32::from_rgb(232, 234, 235);
const MUTED: Color32 = Color32::from_rgb(158, 164, 168);

pub fn style(ui: &mut Ui) {
    let style = ui.style_mut();
    style.spacing.item_spacing = Vec2::new(6., 8.);
    style.spacing.button_padding = Vec2::new(7., 5.);
    style.spacing.interact_size.y = 28.;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(40, 42, 43);
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_gray(70));
    style.visuals.selection.bg_fill = Color32::from_rgb(25, 91, 102);
    style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
}

pub fn grip(ui: &mut Ui, compact: bool) -> Rect {
    let (rect, response) = ui.allocate_exact_size(
        if compact {
            Vec2::new(18., 32.)
        } else {
            Vec2::new(24., 70.)
        },
        Sense::hover(),
    );
    crate::icons::paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(20.)),
        "Drag panel",
        MUTED,
    );
    crate::test_geometry::record(ui.ctx(), "Drag panel", rect);
    response
        .on_hover_text("Drag here, or Alt+drag or right-drag anywhere on the toolbar")
        .on_hover_cursor(egui::CursorIcon::Grab);
    rect
}

pub fn divider(ui: &mut Ui, compact: bool) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(10., if compact { 34. } else { 70. }),
        Sense::hover(),
    );
    ui.painter().line_segment(
        [
            Pos2::new(rect.center().x, rect.top() + if compact { 6. } else { 12. }),
            Pos2::new(
                rect.center().x,
                rect.bottom() - if compact { 6. } else { 12. },
            ),
        ],
        Stroke::new(1.0_f32, Color32::from_gray(74)),
    );
}

pub fn tool(ui: &mut Ui, label: &str, selected: bool, dropdown: bool, compact: bool) -> Response {
    if compact {
        return icon_tile(ui, label, selected, dropdown);
    }
    let width = match label {
        "Privacy" | "Blur" | "Pixelate" | "Censor" | "Strong blur" | "Strong pixelate" => 84.,
        "Shapes" | "Rectangle" | "Ellipse" | "Star" | "Heart" | "N-gon" | "Triangle"
        | "Diamond" | "Hexagon" => 96.,
        "Select" | "Eraser" => 76.,
        "Highlights" | "Highlight" | "Blur highlight" => 96.,
        "Pen" | "Pencil" | "Brush" => 70.,
        _ => 68.,
    };
    tile(ui, label, width, selected, dropdown, false)
}

pub fn action_width(label: &str, compact: bool) -> f32 {
    if compact {
        return 32.;
    }
    (match label {
        "Copy" => 50.,
        "Close" => 36.,
        "Save as..." => 80.,
        _ => 56.,
    }) * 1.1
}

pub fn action(
    ui: &mut Ui,
    label: &str,
    bindings: &cookie_cutter_core::shortcuts::ShortcutBindings,
    compact: bool,
) -> Response {
    if compact {
        return icon_tile(ui, label, false, false)
            .on_hover_text(crate::shortcuts::action_hint(bindings, label));
    }
    tile(
        ui,
        label,
        action_width(label, false),
        false,
        false,
        label == "Copy",
    )
    .on_hover_text(crate::shortcuts::action_hint(bindings, label))
}

fn tile(
    ui: &mut Ui,
    label: &str,
    width: f32,
    selected: bool,
    dropdown: bool,
    primary: bool,
) -> Response {
    let multiline = matches!(
        label,
        "Strong blur" | "Strong pixelate" | "Blur highlight" | "Send to Pantry"
    );
    let label_text = match label {
        "Strong blur" => "Strong\nblur",
        "Strong pixelate" => "Strong\npixelate",
        "Blur highlight" => "Blur\nhighlight",
        "Send to Pantry" => "Send to\nPantry",
        _ => label,
    };
    let label_font = FontId::proportional(if multiline { 12. } else { 14. });
    let label_width = ui
        .painter()
        .layout_no_wrap(label_text.into(), label_font.clone(), TEXT)
        .size()
        .x;
    // Keep the caption and chevron together, with six pixels between them.
    let caption_width = label_width + if dropdown { 18. } else { 0. };
    let width = if dropdown {
        width.max(caption_width + 14.)
    } else {
        width
    };
    let id = egui::Id::new("ribbon-tile");
    let result = egui::Button::new(egui::Atom::custom(id, Vec2::new(width, 60.)))
        .frame(false)
        .atom_ui(ui);
    let response = result.response;
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let rect = response.rect;
    let active = response.hovered() || response.has_focus() || response.is_pointer_button_down_on();
    let qr_selected = selected && label == "QR";
    let color = if primary || qr_selected {
        Color32::WHITE
    } else if selected {
        ACCENT
    } else {
        TEXT
    };
    if ui.is_rect_visible(rect) {
        if primary || qr_selected || active {
            let fill = if primary || qr_selected {
                if active {
                    Color32::from_rgb(30, 174, 199)
                } else {
                    Color32::from_rgb(28, 158, 184)
                }
            } else {
                Color32::from_gray(53)
            };
            ui.painter().rect_filled(rect, 5., fill);
            if response.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    5.,
                    Stroke::new(1.0_f32, ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let center = rect.center();
        if label == "Close" {
            crate::icons::paint(
                ui.painter(),
                Rect::from_center_size(center, Vec2::splat(20.)),
                "Close",
                color,
            );
        } else {
            let icon_y = rect.top() + if multiline { 17. } else { 21. };
            crate::icons::paint(
                ui.painter(),
                Rect::from_center_size(Pos2::new(center.x, icon_y), Vec2::splat(24.)),
                label,
                color,
            );
            let label_x = center.x - if dropdown { 9. } else { 0. };
            let label_y = rect.top() + if multiline { 46. } else { 49. };
            let label_rect = ui.painter().text(
                Pos2::new(label_x, label_y),
                Align2::CENTER_CENTER,
                label_text,
                label_font,
                color,
            );
            crate::test_geometry::record(ui.ctx(), &format!("{label} label"), label_rect);
            if dropdown {
                let x = label_rect.right() + 12.;
                crate::icons::paint(
                    ui.painter(),
                    Rect::from_center_size(Pos2::new(x, label_y), Vec2::splat(12.)),
                    "Menu arrow",
                    color,
                );
            }
        }
    }
    crate::test_geometry::record(ui.ctx(), label, rect);
    response
}

pub fn icon_tile(ui: &mut Ui, label: &str, selected: bool, dropdown: bool) -> Response {
    let width = if dropdown { 44. } else { 32. };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let primary = label == "Copy" || selected && label == "QR";
    let active = response.hovered() || response.has_focus() || response.is_pointer_button_down_on();
    let ink = if primary {
        Color32::WHITE
    } else if selected {
        ACCENT
    } else {
        TEXT
    };
    if primary || active {
        let fill = if !primary {
            Color32::from_gray(53)
        } else if active {
            Color32::from_rgb(30, 174, 199)
        } else {
            Color32::from_rgb(28, 158, 184)
        };
        ui.painter().rect_filled(rect, 5., fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            5.,
            Stroke::new(1.0_f32, ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    let center = rect.left_center() + Vec2::new(16., 0.);
    crate::icons::paint(
        ui.painter(),
        Rect::from_center_size(center, Vec2::splat(19.)),
        label,
        ink,
    );
    if dropdown {
        crate::icons::paint(
            ui.painter(),
            Rect::from_center_size(center + Vec2::new(19., 0.), Vec2::splat(12.)),
            "Menu arrow",
            ink,
        );
    }
    crate::test_geometry::record(ui.ctx(), label, rect);
    response
}
