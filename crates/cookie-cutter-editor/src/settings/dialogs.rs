//! The selected centered dialog family, shared by settings confirmations.
use super::{chrome, widgets};
use egui::{Color32, Vec2};

pub(super) const BUTTON_SIZE: Vec2 = Vec2::new(122., 44.);

pub(super) fn show<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: &str,
    action_count: usize,
    body: impl FnOnce(&mut egui::Ui),
    actions: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::ModalResponse<R> {
    let width = ovenling_ui::DIALOG_WIDTH.min(ctx.content_rect().width() - 48.);
    let frame = egui::Frame::popup(&ctx.style())
        .fill(ctx.style().visuals.panel_fill)
        .stroke(egui::Stroke::new(
            1.0_f32,
            ctx.style().visuals.widgets.inactive.bg_stroke.color,
        ))
        .corner_radius(ovenling_ui::WINDOW_RADIUS)
        .inner_margin(28);
    let modal = egui::Modal::new(egui::Id::new(id))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(width - 56.);
            ui.spacing_mut().item_spacing.y = 0.;
            ui.vertical_centered(|ui| {
                let top = ui.cursor().top();
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.), egui::Sense::hover());
                crate::icons::paint(ui.painter(), rect, icon, ui.visuals().text_color());
                crate::test_geometry::record(ctx, &format!("{title} icon"), rect);
                ui.add_space(ovenling_ui::GAP_LG);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(title)
                            .size(24.)
                            .family(egui::FontFamily::Name("Settings heading".into())),
                    )
                    .wrap(),
                );
                ui.add_space(20.);
                let header_height = ui.cursor().top() - top;
                let body_height =
                    (ctx.content_rect().height() - 48. - 56. - header_height - 24. - BUTTON_SIZE.y)
                        .max(44.);
                let scroll = egui::ScrollArea::vertical()
                    .id_salt((id, "body"))
                    .max_height(body_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.vertical_centered(body);
                    });
                if scroll.content_size.y > scroll.inner_rect.height() {
                    keyboard_scroll(ui, title, scroll);
                }
                ui.add_space(ovenling_ui::GAP_XL);
                let row_width = BUTTON_SIZE.x * action_count as f32
                    + 12. * action_count.saturating_sub(1) as f32;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.;
                    ui.add_space(((ui.available_width() - row_width) / 2.).max(0.));
                    actions(ui)
                })
                .inner
            })
            .inner
        });
    crate::test_geometry::record(ctx, &format!("{title} dialog"), modal.response.rect);
    modal
}

fn keyboard_scroll<R>(
    ui: &egui::Ui,
    title: &str,
    mut scroll: egui::scroll_area::ScrollAreaOutput<R>,
) {
    let response = ui.interact(
        scroll.inner_rect,
        scroll.id.with("keyboard"),
        egui::Sense::focusable_noninteractive(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Other, true, format!("{title} contents"))
    });
    crate::test_geometry::record(ui.ctx(), &format!("{title} contents"), response.rect);
    if !response.has_focus() {
        return;
    }
    crate::test_geometry::record(
        ui.ctx(),
        &format!("Focused {title} contents"),
        response.rect,
    );
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            response.id,
            egui::EventFilter {
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });
    ui.painter().rect_stroke(
        response.rect.expand(3.),
        4,
        egui::Stroke::new(1.0_f32, ovenling_ui::surface(ui, chrome::ACCENT)),
        egui::StrokeKind::Outside,
    );
    let max_offset = (scroll.content_size.y - scroll.inner_rect.height()).max(0.);
    let previous = scroll.state.offset.y;
    ui.input_mut(|input| {
        for (key, delta) in [
            (egui::Key::ArrowUp, -40.),
            (egui::Key::ArrowDown, 40.),
            (egui::Key::PageUp, -scroll.inner_rect.height()),
            (egui::Key::PageDown, scroll.inner_rect.height()),
        ] {
            scroll.state.offset.y +=
                delta * input.count_and_consume_key(egui::Modifiers::NONE, key) as f32;
        }
        if input.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
            scroll.state.offset.y = 0.;
        }
        if input.consume_key(egui::Modifiers::NONE, egui::Key::End) {
            scroll.state.offset.y = max_offset;
        }
    });
    scroll.state.offset.y = scroll.state.offset.y.clamp(0., max_offset);
    if previous != scroll.state.offset.y {
        scroll.state.store(ui.ctx(), scroll.id);
        ui.ctx().request_repaint();
    }
}

pub(super) fn button(
    ui: &mut egui::Ui,
    title: &str,
    geometry: &str,
    enabled: bool,
    primary: bool,
) -> egui::Response {
    let response = ui
        .scope(|ui| {
            widgets::button_visuals(ui, primary);
            let label = egui::RichText::new(title).size(16.);
            let label = if primary {
                label.color(Color32::BLACK)
            } else {
                label
            };
            ui.add_enabled(enabled, egui::Button::new(label).min_size(BUTTON_SIZE))
        })
        .inner;
    crate::test_geometry::record(ui.ctx(), geometry, response.rect);
    if response.has_focus() {
        crate::test_geometry::record(ui.ctx(), &format!("Focused {geometry}"), response.rect);
    }
    response
}

pub(super) fn description(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .size(ovenling_ui::BODY_SIZE)
                .color(ovenling_ui::muted(ui)),
        )
        .wrap(),
    );
}
