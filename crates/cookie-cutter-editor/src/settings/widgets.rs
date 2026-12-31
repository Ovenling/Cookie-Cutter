//! Shared desktop form rows, checkboxes and numeric controls.
use egui::{Align, FontId, Pos2, Rect, Response, Sense, Vec2};
use std::ops::RangeInclusive;

pub use ovenling_ui::{CONTROL_HEIGHT, button_visuals, motion};
const CONTROL_WIDTH: f32 = 276.;

/// The checkbox and its caption share one keyboard and pointer target.
pub fn toggle(ui: &mut egui::Ui, value: &mut bool, title: &str) -> Response {
    let (response, rect, label_rect) = ovenling_ui::switch_row(ui, value, title);
    let row = response.rect;
    if response.has_focus() || response.hovered() {
        let outline = rect.expand(2.);
        crate::test_geometry::record(ui.ctx(), &format!("{title} outline"), outline);
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, title)
    });
    crate::test_geometry::record(ui.ctx(), title, rect);
    crate::test_geometry::record(ui.ctx(), &format!("{title} label"), label_rect);
    crate::test_geometry::record(ui.ctx(), &format!("{title} row"), row);
    response
}

pub(super) fn heading(ui: &mut egui::Ui, text: &str) -> Rect {
    ovenling_ui::heading(ui, text)
}

pub fn groups(
    ui: &mut egui::Ui,
    titles: &[&str],
    geometry_prefix: &str,
    mut show: impl FnMut(&mut egui::Ui, usize),
) {
    let columns = if ui.available_width() >= 764. && titles.len() > 1 {
        2
    } else {
        1
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 46.;
        for (row, pair) in titles.chunks(columns).enumerate() {
            if row > 0 {
                ui.add_space(22.);
            }
            let top = ui.cursor().top();
            let center = ui.available_rect_before_wrap().center().x;
            ui.columns(columns, |uis| {
                for (column, (ui, title)) in uis.iter_mut().zip(pair).enumerate() {
                    ui.spacing_mut().item_spacing = egui::vec2(8., 0.);
                    let heading = heading(ui, title);
                    crate::test_geometry::record(
                        ui.ctx(),
                        &format!("{geometry_prefix} {title}"),
                        heading,
                    );
                    show(ui, row * columns + column);
                }
            });
            if columns == 2 && pair.len() == 2 {
                ui.painter().vline(
                    center,
                    top..=ui.cursor().top(),
                    ui.visuals().widgets.noninteractive.bg_stroke,
                );
            }
        }
    });
}

pub fn form_field(
    ui: &mut egui::Ui,
    title: &str,
    description: Option<&str>,
    full_width: bool,
    add_control: impl FnOnce(&mut egui::Ui),
) {
    let width = ui.available_width();
    let stacked = full_width || width < 354.;
    let control_width = if stacked {
        width
    } else {
        (width - ovenling_ui::label_width(width) - 12.).min(CONTROL_WIDTH)
    };
    let label_width = if stacked {
        width
    } else {
        width - control_width - 12.
    };
    let label_name = title;
    let title = egui::WidgetText::from(egui::RichText::new(title).size(ovenling_ui::BODY_SIZE))
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Wrap),
            label_width,
            FontId::proportional(ovenling_ui::BODY_SIZE),
        );
    let description = description.map(|text| {
        egui::WidgetText::from(
            egui::RichText::new(text)
                .size(ovenling_ui::BODY_SIZE)
                .color(ovenling_ui::muted(ui)),
        )
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Wrap),
            label_width,
            FontId::proportional(ovenling_ui::BODY_SIZE),
        )
    });
    let label_height = title.size().y + description.as_ref().map_or(0., |text| text.size().y + 4.);
    let height = if stacked {
        label_height + 4. + CONTROL_HEIGHT + 10.
    } else {
        label_height.max(CONTROL_HEIGHT) + 10.
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let label_top = if stacked {
        rect.top() + 4.
    } else {
        rect.center().y - label_height / 2.
    };
    let label_rect = Rect::from_min_size(
        Pos2::new(rect.left(), label_top),
        Vec2::new(label_width, label_height),
    );
    let mut label_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(label_rect)
            .layout(egui::Layout::top_down(Align::Min)),
    );
    label_ui.spacing_mut().item_spacing.y = 4.;
    label_ui.add(egui::Label::new(title));
    if let Some(description) = description {
        label_ui.add(egui::Label::new(description));
    }
    let control_top = if stacked {
        label_rect.bottom() + 4.
    } else {
        rect.center().y - CONTROL_HEIGHT / 2.
    };
    let control_rect = Rect::from_min_size(
        Pos2::new(rect.right() - control_width, control_top),
        Vec2::new(control_width, CONTROL_HEIGHT),
    );
    let mut control_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(control_rect)
            .layout(egui::Layout::left_to_right(Align::Center)),
    );
    control_ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
    control_ui.spacing_mut().button_padding = Vec2::new(8., 4.);
    add_control(&mut control_ui);
    crate::test_geometry::record(ui.ctx(), &format!("{label_name} label"), label_rect);
}

pub fn number<Num: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    title: &str,
    value: &mut Num,
    range: RangeInclusive<Num>,
    step: f64,
    suffix: &str,
) -> Response {
    let result = ovenling_ui::number(ui, ui.available_width(), title, value, range, step, suffix);
    crate::test_geometry::record(ui.ctx(), title, result.rect);
    for (verb, r) in [
        ("Increase", &result.increase),
        ("Decrease", &result.decrease),
    ] {
        let name = format!("{verb} {title}");
        crate::test_geometry::record(ui.ctx(), &name, r.rect);
    }
    result.response()
}
pub(super) fn icon_button(
    ui: &mut egui::Ui,
    rect: Rect,
    icon: &str,
    title: &str,
    enabled: bool,
) -> Response {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.spacing_mut().interact_size = rect.size();
    child.spacing_mut().button_padding = Vec2::ZERO;
    let response = child
        .add_enabled_ui(enabled, |ui| {
            let response = ui.add_sized(rect.size(), egui::Button::new("").frame(false));
            crate::icons::paint(
                ui.painter(),
                Rect::from_center_size(rect.center(), Vec2::splat(rect.height().min(18.))),
                icon,
                ui.style().interact(&response).text_color(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title)
            });
            response
        })
        .inner
        .on_hover_text(title);
    crate::test_geometry::record(ui.ctx(), title, response.rect);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        value: &mut bool,
        events: Vec<egui::Event>,
        enabled: bool,
        leading_label: bool,
    ) -> (egui::FullOutput, Response) {
        let mut response = None;
        let output = ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    if leading_label {
                        ui.label("Related setting");
                    }
                    response = Some(
                        ui.add_enabled_ui(enabled, |ui| toggle(ui, value, "Include cursor"))
                            .inner,
                    );
                });
            },
        );
        (output, response.unwrap())
    }

    fn checkbox_bounds(ctx: &egui::Context) -> Rect {
        let bounds: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [left, top, right, bottom] = bounds["Include cursor"];
        Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom))
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn checkbox_focus_outline_stays_centered_at_fractional_scales() {
        for density in [1., 1.25, 1.5, 2.] {
            let ctx = crate::ui_fonts::settings_context();
            ctx.set_pixels_per_point(density);
            let mut value = false;
            frame(&ctx, &mut value, vec![], true, false);
            let initial = checkbox_bounds(&ctx);
            let (output, hovered) = frame(
                &ctx,
                &mut value,
                vec![egui::Event::PointerMoved(initial.center())],
                true,
                false,
            );
            assert!(hovered.hovered());
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape,egui::Shape::Rect(r)
                if r.rect==initial.expand(2.) && r.stroke.color==super::super::chrome::ACCENT))
            );
            assert_eq!(checkbox_bounds(&ctx), initial);
        }
    }

    #[test]
    fn toggle_supports_keyboard_mouse_and_accessibility_with_reduced_motion() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.);
        let mut value = false;
        let (_, initial) = frame(&ctx, &mut value, vec![], true, false);
        let (_, focused) = frame(&ctx, &mut value, vec![key(egui::Key::Tab)], true, false);
        assert!(focused.has_focus());
        let (output, changed) = frame(&ctx, &mut value, vec![key(egui::Key::Space)], true, false);
        assert!(value);
        assert!(changed.changed());
        let checkbox = checkbox_bounds(&ctx);
        assert_eq!(checkbox.size(), ovenling_ui::SWITCH_SIZE);
        assert!(changed.rect.contains_rect(checkbox));
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape,egui::Shape::Rect(r)
            if r.rect==checkbox && r.fill==super::super::chrome::ACCENT)),
            "zero motion must settle immediately"
        );
        let info = output
            .platform_output
            .events
            .iter()
            .find_map(|event| match event {
                egui::output::OutputEvent::Clicked(info) => Some(info),
                _ => None,
            })
            .expect("changed checkbox accessibility event");
        assert_eq!(info.typ, egui::WidgetType::Checkbox);
        assert_eq!(info.label.as_deref(), Some("Include cursor"));
        assert_eq!(info.selected, Some(true));
        let (_, relocated) = frame(&ctx, &mut value, vec![], true, true);
        assert_eq!(
            relocated.id, initial.id,
            "a neighboring control must not change checkbox identity"
        );
        assert!(relocated.has_focus());
        let position = relocated.rect.center();
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut value,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                true,
                true,
            );
        }
        assert!(!value, "pointer input must toggle the same setting");
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut value,
                vec![egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
                false,
                true,
            );
        }
        assert!(!value, "disabled checkboxes must ignore pointer input");
    }
}
