//! Rotation feedback uses the same corner hit test as the retained controller.
use cookie_cutter_core::{
    GlobalLogical, HitTarget, InteractionConfig, Point, ToolKind, config::EditorConfig,
    object_selection_handle_hit,
};
use cookie_cutter_editor_protocol::CanvasState;
use egui::{Color32, Context, Pos2, Rect, Shape, Stroke, Vec2};

pub fn paint(
    ctx: &Context,
    tool: ToolKind,
    editor: &EditorConfig,
    scene: &CanvasState,
    document: cookie_cutter_core::Rect<GlobalLogical>,
    target: Rect,
    dialog: bool,
) -> bool {
    let Some(pos) = ctx.pointer_hover_pos() else {
        return false;
    };
    if dialog || !crate::brush_cursor::on_canvas(ctx, pos) {
        return false;
    }
    if !scene.rotating_objects {
        if !(tool == ToolKind::Pointer || tool.creates_scene_object())
            || !target.contains(pos)
            || scene.object_marquee.is_some()
            || ctx.input(|i| i.pointer.any_down())
        {
            return false;
        }
        let point = Point::new(
            document.min.x + f64::from((pos.x - target.min.x) / target.width()) * document.width(),
            document.min.y
                + f64::from((pos.y - target.min.y) / target.height()) * document.height(),
        );
        let config = InteractionConfig {
            handle_size: editor.handle_size,
            hit_slop: editor.hit_slop,
            minimum_region_size: editor.minimum_region_size,
        };
        if object_selection_handle_hit(&scene.objects, &scene.selected_objects, point, config)
            != Some(HitTarget::RotationHandle)
        {
            return false;
        }
    }
    paint_arrow(ctx, pos);
    true
}

fn paint_arrow(ctx: &Context, pos: Pos2) {
    // A curved double arrow remains legible against both light and dark captures.
    let start = -0.4_f32;
    let end = 4.0_f32;
    let radius = 8.0;
    let arc: Vec<_> = (0..=24)
        .map(|i| pos + Vec2::angled(start + (end - start) * i as f32 / 24.0) * radius)
        .collect();
    let heads: Vec<_> = [(start, -1.0), (end, 1.0)]
        .into_iter()
        .map(|(angle, direction)| {
            let radial = Vec2::angled(angle);
            let tangent = Vec2::new(-radial.y, radial.x) * direction;
            let tip = pos + radial * radius;
            vec![
                tip - tangent * 4.0 + radial * 3.0,
                tip,
                tip - tangent * 4.0 - radial * 3.0,
            ]
        })
        .collect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        "rotation-cursor".into(),
    ));
    for (width, color) in [(3.5_f32, Color32::BLACK), (1.5_f32, Color32::WHITE)] {
        for path in std::iter::once(&arc).chain(&heads) {
            painter.add(Shape::line(path.clone(), Stroke::new(width, color)));
        }
    }
    ctx.set_cursor_icon(egui::CursorIcon::None);
    crate::test_geometry::record(
        ctx,
        "Rotation cursor",
        Rect::from_center_size(pos, Vec2::splat(24.0)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::{
        Affine, SceneObject,
        scene::{Rgba, SceneObjectPayload, ShapeStyle},
    };

    fn scene() -> CanvasState {
        let object = SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, -900.0, -100.0),
            cookie_cutter_core::Rect::from_xywh(0.0, 0.0, 100.0, 100.0).unwrap(),
            SceneObjectPayload::Rectangle(ShapeStyle {
                shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                sides: 5.0,
                stroke_color: Rgba::RED,
                stroke_width: 1.0,
                fill_color: Rgba::RED,
                corner_radius: 0.0,
            }),
        )
        .unwrap();
        CanvasState {
            dim_amount: 0.0,
            notice: None,
            regions: vec![],
            undimmed_regions: vec![],
            padded_regions: vec![],
            export_scale_120: 120,
            selected_objects: vec![object.id],
            objects: vec![object],
            selected_regions: vec![],
            rotating_objects: false,
            editing_object: None,
            object_marquee: None,
        }
    }

    #[test]
    fn cursor_matches_corner_hits_for_selector_and_drawing_tools_at_native_and_fitted_scales() {
        let scene = scene();
        let document = cookie_cutter_core::Rect::from_xywh(-1000.0, -200.0, 800.0, 600.0).unwrap();
        for native_scale in [1.0_f32, 1.25, 2.0] {
            for fit in [1.0_f32, 0.5] {
                let target =
                    Rect::from_min_size(Pos2::new(50.0, 50.0), Vec2::new(800.0, 600.0) * fit);
                for tool in [
                    ToolKind::Pointer,
                    ToolKind::Rectangle,
                    ToolKind::Pencil,
                    ToolKind::Brush,
                ] {
                    for (relative, expected) in [
                        (Pos2::new(88.0, 88.0), true),
                        (Pos2::new(212.0, 88.0), true),
                        (Pos2::new(212.0, 212.0), true),
                        (Pos2::new(88.0, 212.0), true),
                        (Pos2::new(100.0, 100.0), false),
                        (Pos2::new(150.0, 150.0), false),
                        (Pos2::new(150.0, 88.0), false),
                        (Pos2::new(60.0, 60.0), false),
                    ] {
                        let ctx = crate::ui_fonts::context();
                        let pos = target.min + relative.to_vec2() * fit;
                        let mut input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                Vec2::new(1000.0, 800.0),
                            )),
                            events: vec![egui::Event::PointerMoved(pos)],
                            ..Default::default()
                        };
                        input
                            .viewports
                            .get_mut(&egui::ViewportId::ROOT)
                            .unwrap()
                            .native_pixels_per_point = Some(native_scale);
                        let output = ctx.run(input, |ctx| {
                            assert_eq!(
                                paint(
                                    ctx,
                                    tool,
                                    &EditorConfig::default(),
                                    &scene,
                                    document,
                                    target,
                                    false
                                ),
                                expected,
                                "{tool:?} at {relative:?}, fit={fit}, native={native_scale}"
                            );
                        });
                        assert_eq!(
                            output.platform_output.cursor_icon == egui::CursorIcon::None,
                            expected
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rotation_cursor_stays_during_drag_and_respects_dialogs_and_toolbar() {
        let mut scene = scene();
        let document = cookie_cutter_core::Rect::from_xywh(-1000.0, -200.0, 800.0, 600.0).unwrap();
        let target = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        for (rotating, dialog, toolbar, expected) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            scene.rotating_objects = rotating;
            let ctx = crate::ui_fonts::context();
            let pos = Pos2::new(350.0, 350.0);
            for frame in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(target),
                        events: vec![egui::Event::PointerMoved(pos)],
                        ..Default::default()
                    },
                    |ctx| {
                        if toolbar {
                            egui::Area::new("toolbar".into())
                                .fixed_pos(pos - Vec2::splat(30.0))
                                .show(ctx, |ui| {
                                    ui.allocate_space(Vec2::splat(100.0));
                                });
                        }
                        let painted = paint(
                            ctx,
                            ToolKind::Pointer,
                            &EditorConfig::default(),
                            &scene,
                            document,
                            target,
                            dialog,
                        );
                        if frame == 2 {
                            assert_eq!(painted, expected);
                        }
                    },
                );
            }
        }
    }
}
