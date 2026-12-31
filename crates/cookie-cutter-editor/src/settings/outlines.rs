//! Ordered outline palettes with the same color/opacity picker as other settings.
use super::{fields, widgets};
use cookie_cutter_core::config::HexColor;
use egui::{Sense, Vec2};
use toml::Value;

pub(super) fn show(ui: &mut egui::Ui, key: &str, colors: &mut Vec<Value>) {
    let title = fields::label(key);
    let singular = title.trim_end_matches('s');
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(6.);
        let heading = ui.label(egui::RichText::new(&title).size(ovenling_ui::BODY_SIZE));
        crate::test_geometry::record(ui.ctx(), &format!("{title} label"), heading.rect);
        preview(ui, &title, colors);
        let count = colors.len();
        let mut action = None;
        for (index, color) in colors.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                let name = format!("{singular} {}", index + 1);
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = widgets::CONTROL_HEIGHT;
                    let width = ui.available_width() - 3. * (32. + 6.);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, widgets::CONTROL_HEIGHT),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if let Some(text) = color.as_str()
                                && let Some(hsv) = fields::color_button(ui, &name, text, None)
                            {
                                let [r, g, b, a] = hsv.to_srgba_unmultiplied();
                                *color = Value::String(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"));
                            }
                        },
                    );
                    for (icon, label, enabled, target) in [
                        (
                            "Raise",
                            format!("Move {name} up"),
                            index > 0,
                            Some(index.saturating_sub(1)),
                        ),
                        (
                            "Lower",
                            format!("Move {name} down"),
                            index + 1 < count,
                            Some(index + 1),
                        ),
                        ("Remove", format!("Remove {name}"), true, None),
                    ] {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.), Sense::hover());
                        if widgets::icon_button(ui, rect, icon, &label, enabled).clicked() {
                            action = Some((index, target));
                        }
                    }
                });
            });
        }
        if let Some((index, target)) = action {
            if let Some(target) = target {
                colors.swap(index, target);
            } else {
                colors.remove(index);
            }
        }
        let icon = egui::Id::new("add-outline-color-icon");
        let result = egui::Button::new((
            egui::Atom::custom(icon, Vec2::splat(ovenling_ui::ICON_SIZE)),
            "Add color",
        ))
        .min_size(Vec2::new(ui.available_width(), 36.))
        .atom_ui(ui);
        if let Some(rect) = result.rect(icon) {
            crate::icons::paint(
                ui.painter(),
                rect,
                "Increase",
                ui.style().interact(&result.response).text_color(),
            );
        }
        result.response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("Add {singular}"),
            )
        });
        crate::test_geometry::record(ui.ctx(), &format!("Add {singular}"), result.response.rect);
        if result.response.clicked() {
            colors.push(Value::String("#ffffff".into()));
        }
    });
    ui.add_space(20.);
}

fn preview(ui: &mut egui::Ui, title: &str, colors: &[Value]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 48.), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 6., super::chrome::PREVIEW);
    let border = rect.shrink(9.);
    let palette: Vec<_> = colors
        .iter()
        .filter_map(Value::as_str)
        .map(|text| HexColor(text.into()))
        .collect();
    crate::outline::selection_outline(
        painter,
        vec![
            border.left_top(),
            border.right_top(),
            border.right_bottom(),
            border.left_bottom(),
        ],
        &palette,
        0.,
        0.,
    );
    let status = match colors.len() {
        0 => "Hidden · add a color to show".into(),
        1 => "Solid outline".into(),
        count => format!("Repeating outline · {count} colors"),
    };
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        status,
        egui::FontId::proportional(ovenling_ui::SMALL_SIZE),
        ovenling_ui::muted(ui),
    );
    crate::test_geometry::record(ui.ctx(), &format!("{title} preview"), rect);
}
