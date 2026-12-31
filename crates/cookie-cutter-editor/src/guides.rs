//! Shared, non-exported selection handles, guides and annotation outlines.
pub use crate::outline::outline_color;
use crate::outline::selection_outline;
use cookie_cutter_core::{
    GlobalLogical, Local, Point, Rect, SceneObject,
    geometry::CoordinateSpace,
    scene::SceneObjectPayload,
    selection_geometry::{object_selection_bounds, object_selection_outline_points},
};
use cookie_cutter_editor_protocol::{CanvasState, CanvasStrokeSegment};
use egui::{Color32, Pos2, Vec2};

pub fn mapped_rect(
    rect: Rect<GlobalLogical>,
    document: Rect<GlobalLogical>,
    target: egui::Rect,
) -> egui::Rect {
    egui::Rect::from_min_max(
        mapped_point(rect.min, document, target),
        mapped_point(rect.max, document, target),
    )
}
fn mapped_point(
    point: Point<GlobalLogical>,
    document: Rect<GlobalLogical>,
    target: egui::Rect,
) -> Pos2 {
    Pos2::new(
        target.min.x + ((point.x - document.min.x) / document.width()) as f32 * target.width(),
        target.min.y + ((point.y - document.min.y) / document.height()) as f32 * target.height(),
    )
}

#[derive(Clone, Copy)]
pub struct Preview<'a> {
    pub scene: &'a CanvasState,
    pub padded_regions: &'a [Rect<GlobalLogical>],
}

pub fn chrome(
    painter: &egui::Painter,
    editor: &cookie_cutter_core::config::EditorConfig,
    preview: Preview<'_>,
    strokes: &[CanvasStrokeSegment],
    document: Rect<GlobalLogical>,
    target: egui::Rect,
    time: f32,
) {
    let scene = preview.scene;
    let mut painter = painter.with_clip_rect(target);
    // Keep the animated guides in a separate egui mesh from the static
    // toolbar. Extending a fullscreen scissor past the viewport origin keeps
    // its physical pixel coverage identical after clipping to the framebuffer.
    if painter.clip_rect().min == Pos2::ZERO {
        let mut clip = painter.clip_rect();
        clip.min.x = -1.;
        painter.set_clip_rect(clip);
    }
    let point = |p| mapped_point(p, document, target);
    let outline = |points, animated| {
        selection_outline(
            &painter,
            points,
            if animated {
                &editor.selection_colors
            } else {
                &editor.region_colors
            },
            if animated {
                editor.selection_animation_speed
            } else {
                0.
            },
            time,
        )
    };
    let box_outline = |rect: Rect<GlobalLogical>, animated| {
        outline(
            vec![
                point(rect.min),
                point(Point::new(rect.max.x, rect.min.y)),
                point(rect.max),
                point(Point::new(rect.min.x, rect.max.y)),
            ],
            animated,
        );
    };
    let object_outline = |object: &SceneObject, animated| {
        if matches!(object.payload, SceneObjectPayload::Step(_)) {
            let bounds = object.local_bounds;
            let center = Point::<Local>::new(
                (bounds.min.x + bounds.max.x) / 2.,
                (bounds.min.y + bounds.max.y) / 2.,
            );
            outline(
                (0..64)
                    .map(|i| {
                        let angle = f64::from(i) * std::f64::consts::TAU / 64.;
                        point(object.transform.transform_point(Point::new(
                            center.x + angle.cos() * bounds.width() / 2.,
                            center.y + angle.sin() * bounds.height() / 2.,
                        )))
                    })
                    .collect(),
                animated,
            );
        } else {
            outline(
                object_selection_outline_points(object).map(point).to_vec(),
                animated,
            );
        }
    };
    let handles = |points: &[Point<GlobalLogical>]| {
        for p in points {
            let rect = egui::Rect::from_center_size(point(*p), Vec2::splat(6.));
            painter.rect_filled(rect, 0., Color32::WHITE);
            painter.rect_stroke(rect, 0., (1., Color32::BLACK), egui::StrokeKind::Inside);
        }
    };
    crate::padding::paint(
        &painter,
        scene,
        preview.padded_regions,
        document,
        target,
        editor,
    );
    for region in &scene.regions {
        let selected = scene.selected_regions.contains(&region.id);
        box_outline(region.rect, selected);
        if selected {
            handles(&rect_handle_points(region.rect));
        }
    }
    crate::padding::region_badge(&painter, scene, document, target);
    if let Some(bounds) = scene.object_marquee {
        let r = mapped_rect(bounds, document, target);
        let fill = Color32::from_rgba_unmultiplied(90, 190, 255, 64);
        // With pixel-aligned edges the same fill can be clipped from a
        // stationary quad. Keep the antialiased path for subpixel edges.
        let scale = painter.pixels_per_point();
        if [r.left(), r.top(), r.right(), r.bottom()]
            .into_iter()
            .all(|v| (v * scale).fract() == 0.)
        {
            painter
                .with_clip_rect(r)
                .rect_filled(target.expand(2.), 0., fill);
        } else {
            painter.rect_filled(r, 0., fill);
        }
        painter.rect_stroke(r, 0., (1., Color32::LIGHT_BLUE), egui::StrokeKind::Inside);
        for object in scene
            .objects
            .iter()
            .filter(|o| o.visible && o.global_bounds().intersects(bounds))
        {
            object_outline(object, false);
        }
    } else {
        let selected: Vec<_> = scene
            .objects
            .iter()
            .filter(|o| o.visible && scene.selected_objects.contains(&o.id))
            .collect();
        if selected.len() == 1 {
            let o = selected[0];
            object_outline(o, true);
            handles(&object_handle_points(o));
            if let Some(p) = step_start_handle_point(o) {
                painter.circle_filled(point(p), 4., Color32::WHITE);
                painter.circle_stroke(point(p), 4., (1., Color32::BLACK));
            }
        } else if let Some(bounds) = selected
            .iter()
            .filter_map(|o| object_selection_bounds(o))
            .reduce(Rect::union_bounds)
        {
            box_outline(bounds, true);
            handles(&rect_handle_points(bounds));
        }
    }
    for segment in strokes {
        painter.line_segment(
            [point(segment.from), point(segment.to)],
            (
                segment.width as f32 * target.width() / document.width() as f32,
                Color32::from(egui::Rgba::from_rgba_unmultiplied(
                    segment.red,
                    segment.green,
                    segment.blue,
                    segment.alpha,
                )),
            ),
        );
    }
}

fn rect_handle_points<S: CoordinateSpace>(bounds: Rect<S>) -> [Point<S>; 8] {
    let middle_x = bounds.min.x.midpoint(bounds.max.x);
    let middle_y = bounds.min.y.midpoint(bounds.max.y);
    [
        Point::new(bounds.min.x, bounds.min.y),
        Point::new(middle_x, bounds.min.y),
        Point::new(bounds.max.x, bounds.min.y),
        Point::new(bounds.max.x, middle_y),
        Point::new(bounds.max.x, bounds.max.y),
        Point::new(middle_x, bounds.max.y),
        Point::new(bounds.min.x, bounds.max.y),
        Point::new(bounds.min.x, middle_y),
    ]
}

fn object_handle_points(object: &SceneObject) -> Vec<Point<GlobalLogical>> {
    if let SceneObjectPayload::Arrow(arrow) = &object.payload {
        return vec![
            object.transform.transform_point(arrow.start),
            object.transform.transform_point(arrow.end),
        ];
    }
    rect_handle_points(object.local_bounds)
        .map(|point| object.transform.transform_point(point))
        .into()
}

fn step_start_handle_point(object: &SceneObject) -> Option<Point<GlobalLogical>> {
    let SceneObjectPayload::Step(step) = &object.payload else {
        return None;
    };
    Some(
        object
            .transform
            .transform_point(step.start_handle_point(object.local_bounds)),
    )
}
