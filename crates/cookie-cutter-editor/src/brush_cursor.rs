//! Canvas-only freehand cursor and size adjustment, in document logical units.
use cookie_cutter_core::{ToolKind, config::ToolDefaults};
use egui::{Color32, Context, Pos2, Rect, Stroke};

pub fn diameter(tool: ToolKind, defaults: &ToolDefaults) -> Option<f64> {
    match tool {
        ToolKind::Pencil => Some(defaults.pencil.width),
        ToolKind::Brush => Some(defaults.brush.size),
        ToolKind::Eraser => Some(defaults.eraser.width),
        ToolKind::Step => Some(defaults.step.diameter),
        _ => None,
    }
}

pub fn on_canvas(ctx: &Context, pos: Pos2) -> bool {
    ctx.layer_id_at(pos)
        .is_none_or(|layer| layer.order == egui::Order::Background)
}

pub fn paint(
    ctx: &Context,
    tool: ToolKind,
    defaults: &ToolDefaults,
    target: Rect,
    document_scale: f64,
    dialog: bool,
) {
    let Some(size) = diameter(tool, defaults) else {
        return;
    };
    let Some(pos) = ctx.pointer_hover_pos() else {
        return;
    };
    if dialog || !target.contains(pos) || !on_canvas(ctx, pos) {
        return;
    }
    let radius = (size * document_scale * 0.5) as f32;
    // Native display scaling is applied by egui. Only the document fit belongs
    // here, otherwise fractional outputs would scale the ring twice.
    let painter = ctx
        .layer_painter(egui::LayerId::background())
        .with_clip_rect(target);
    painter.circle_stroke(pos, radius, Stroke::new(3.0_f32, Color32::BLACK));
    painter.circle_stroke(pos, radius, Stroke::new(1.0_f32, Color32::WHITE));
    ctx.set_cursor_icon(egui::CursorIcon::None);
    crate::test_geometry::record(
        ctx,
        "Brush cursor",
        Rect::from_center_size(pos, egui::Vec2::splat(radius * 2.)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, RawInput, Vec2};

    #[test]
    fn ring_matches_fitted_diameter_and_restores_cursor_outside_canvas() {
        for tool in [
            ToolKind::Pencil,
            ToolKind::Brush,
            ToolKind::Eraser,
            ToolKind::Step,
        ] {
            let ctx = crate::ui_fonts::context();
            let defaults = ToolDefaults::default();
            let target = Rect::from_min_size(Pos2::new(50., 50.), Vec2::splat(400.));
            for (pos, dialog, expected) in [
                (Pos2::new(200., 200.), false, true),
                (Pos2::new(20., 20.), false, false),
                (Pos2::new(200., 200.), true, false),
            ] {
                let output = ctx.run(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(500.))),
                        events: vec![Event::PointerMoved(pos)],
                        ..Default::default()
                    },
                    |ctx| {
                        crate::test_geometry::begin_pass(ctx);
                        paint(ctx, tool, &defaults, target, 0.5, dialog);
                    },
                );
                assert_eq!(
                    output.platform_output.cursor_icon == egui::CursorIcon::None,
                    expected
                );
                if expected {
                    let geometry = ctx.data_mut(|d| {
                        d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                            "test-geometry",
                        ))
                        .unwrap()
                    });
                    let r = geometry["Brush cursor"];
                    assert!(
                        (f64::from(r[2] - r[0]) - diameter(tool, &defaults).unwrap() * 0.5).abs()
                            < 1e-4
                    );
                }
            }
        }
    }
}
