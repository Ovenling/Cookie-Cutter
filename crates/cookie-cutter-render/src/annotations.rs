#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use cookie_cutter_core::{
    EditorDocument, ExportPlan, Local, Point, Rect, SceneObject,
    scene::{
        ArrowObject, BrushObject, CapStyle, PencilObject, Rgba, SceneObjectPayload, ShapeStyle,
        StepObject, StrokeSample,
    },
    step::StepGeometry,
};

use crate::pipeline::{PixelBounds, Raster};
use crate::pipeline::{blend_source_over, export_pixel_center, pixel_bounds, transform_max_scale};
use crate::reference::RenderCancellation;
use crate::text::{FallbackTextLayout, TextLayout};
use crate::{Image, RenderError};

#[derive(Debug)]
enum PreparedAnnotation {
    Plain,
    Arrow(Vec<Vec<Point<cookie_cutter_core::GlobalLogical>>>),
    Polygon(Vec<Point<Local>>),
    Text(TextLayout),
    Step(FallbackTextLayout, StepGeometry),
}

pub(crate) fn annotation_bounds(plan: &ExportPlan, object: &SceneObject) -> Option<PixelBounds> {
    let padding = annotation_padding(&object.payload) * transform_max_scale(object).max(1.0);
    pixel_bounds(plan, object.global_bounds(), padding * plan.export_scale())
}

pub(crate) fn render_annotation_window(
    plan: &ExportPlan,
    document: &EditorDocument,
    source: &Image,
    maximum_text_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
    bounds: PixelBounds,
) -> Result<Image, RenderError> {
    let mut image = Image::transparent(bounds.width(), bounds.height())?;
    let mut layer = Raster {
        image: &mut image,
        bounds,
    };
    // Applying an eraser as it is encountered means it affects exactly the
    // annotations below it. An annotation inserted later remains untouched.
    for object in document
        .scene_objects
        .iter()
        .filter(|object| object.visible)
    {
        cancel.checkpoint()?;
        match &object.payload {
            SceneObjectPayload::Pencil(_)
            | SceneObjectPayload::Brush(_)
            | SceneObjectPayload::Rectangle(_)
            | SceneObjectPayload::Ellipse(_)
            | SceneObjectPayload::Arrow(_)
            | SceneObjectPayload::Step(_)
            | SceneObjectPayload::Text(_)
            | SceneObjectPayload::SmartCensor => {
                render_annotation(
                    plan,
                    object,
                    source,
                    &mut layer,
                    maximum_text_raster_bytes,
                    cancel,
                )?;
            }
            SceneObjectPayload::Eraser { .. } => {
                erase_annotations(plan, object, &mut layer, cancel)?;
            }
            _ => {}
        }
    }
    crate::pipeline::zero_transparent_rgb(&mut image, cancel)?;
    Ok(image)
}

fn render_annotation(
    plan: &ExportPlan,
    object: &SceneObject,
    source: &Image,
    layer: &mut Raster<'_>,
    maximum_text_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let inverse = object.transform.inverse().map_err(RenderError::Core)?;
    let Some(bounds) = annotation_bounds(plan, object).and_then(|b| b.intersection(layer.bounds))
    else {
        return Ok(());
    };
    if let SceneObjectPayload::Ellipse(style) = &object.payload
        && object.transform.xy == 0.
        && object.transform.yx == 0.
    {
        return render_ellipse(plan, object, style, layer, bounds, cancel);
    }
    let prepared = match &object.payload {
        SceneObjectPayload::Text(text) => PreparedAnnotation::Text(TextLayout::new_cancellable(
            text,
            object.local_bounds,
            transform_max_scale(object) * plan.export_scale(),
            maximum_text_raster_bytes,
            cancel,
        )?),
        SceneObjectPayload::Step(step) => PreparedAnnotation::Step(
            FallbackTextLayout::centered(
                &step.label.to_string(),
                object.local_bounds,
                object.local_bounds.height() * 0.55,
            ),
            StepGeometry::new(object.local_bounds, step.start),
        ),
        SceneObjectPayload::Arrow(arrow) => {
            PreparedAnnotation::Arrow(cookie_cutter_core::shapes::arrow_polygons(object, arrow))
        }
        SceneObjectPayload::Rectangle(style)
            if style.shape != cookie_cutter_core::config::ShapeKind::Rectangle =>
        {
            PreparedAnnotation::Polygon(cookie_cutter_core::shapes::outline(
                style.shape,
                style.sides,
                object.local_bounds,
            ))
        }
        _ => PreparedAnnotation::Plain,
    };
    let smart_censor_color = matches!(object.payload, SceneObjectPayload::SmartCensor)
        .then(|| estimate_smart_censor_color(plan, object, source, cancel))
        .transpose()?;
    for y in bounds.min_y..bounds.max_y {
        cancel.checkpoint()?;
        for x in bounds.min_x..bounds.max_x {
            let global = export_pixel_center(plan, x, y);
            let local = inverse.transform_point(global);
            let Some(color) =
                annotation_color_at(object, local, global, &prepared, smart_censor_color, cancel)?
            else {
                continue;
            };
            let destination = layer.pixel(x, y).unwrap_or([0; 4]);
            layer.set_pixel(x, y, blend_source_over(destination, color));
        }
    }
    Ok(())
}

fn annotation_color_at(
    object: &SceneObject,
    point: Point<Local>,
    global_point: Point<cookie_cutter_core::GlobalLogical>,
    prepared: &PreparedAnnotation,
    smart_censor_color: Option<[u8; 4]>,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<[u8; 4]>, RenderError> {
    let color = match &object.payload {
        SceneObjectPayload::Pencil(pencil) => color_with_coverage(
            pencil.color,
            stroke_coverage(&pencil.samples, pencil.width, 1.0, point, cancel)?,
        ),
        SceneObjectPayload::Brush(brush) => color_with_coverage(
            brush.color,
            stroke_coverage(&brush.samples, brush.size, brush.hardness, point, cancel)?,
        ),
        SceneObjectPayload::Rectangle(style) => {
            if let PreparedAnnotation::Polygon(points) = prepared {
                polygon_color(object, style, point, points)
            } else {
                shape_color(object, style, object.local_bounds, point, false)
            }
        }
        SceneObjectPayload::Ellipse(style) => {
            shape_color(object, style, object.local_bounds, point, true)
        }
        SceneObjectPayload::Arrow(arrow) => {
            let PreparedAnnotation::Arrow(polygons) = prepared else {
                unreachable!("prepared arrow")
            };
            arrow_color(object, arrow, global_point, polygons)
        }
        SceneObjectPayload::Step(step) => match prepared {
            PreparedAnnotation::Step(layout, geometry) => {
                step_color(step, *geometry, point, layout)
            }
            _ => unreachable!("prepared step"),
        },
        SceneObjectPayload::Text(_) => {
            if object.local_bounds.contains(point) {
                match prepared {
                    PreparedAnnotation::Text(layout) => layout.pixel(point),
                    _ => unreachable!("prepared text"),
                }
            } else {
                None
            }
        }
        SceneObjectPayload::SmartCensor => object
            .local_bounds
            .contains(point)
            .then_some(smart_censor_color.unwrap_or([0, 0, 0, 255])),
        _ => None,
    };
    Ok(color)
}

const SMART_CENSOR_SAMPLE_AXIS: u32 = 16;
const SMART_CENSOR_COLOR_BINS: usize = 4_096;
const SMART_CENSOR_SAMPLE_MARGIN: u32 = 2;

fn estimate_smart_censor_color(
    plan: &ExportPlan,
    object: &SceneObject,
    source: &Image,
    cancel: &RenderCancellation<'_>,
) -> Result<[u8; 4], RenderError> {
    let Some(bounds) = pixel_bounds(plan, object.global_bounds(), 0.0) else {
        return Ok([0, 0, 0, 255]);
    };
    let mut counts = [0_u16; SMART_CENSOR_COLOR_BINS];
    let sample_bounds =
        smart_censor_background_sample_bounds(bounds, source.width(), source.height());
    visit_smart_censor_sample_bounds(&sample_bounds, |x, y| {
        if let Some(pixel) = source.pixel(x, y) {
            counts[smart_censor_color_bin(pixel)] =
                counts[smart_censor_color_bin(pixel)].saturating_add(1);
        }
    });
    cancel.checkpoint()?;
    let winner = counts
        .iter()
        .enumerate()
        .max_by_key(|(index, count)| (**count, std::cmp::Reverse(*index)))
        .map_or(0, |(index, _)| index);
    let mut sums = [0_u32; 3];
    let mut samples = 0_u32;
    visit_smart_censor_sample_bounds(&sample_bounds, |x, y| {
        if let Some(pixel) = source.pixel(x, y)
            && smart_censor_color_bin(pixel) == winner
        {
            sums[0] = sums[0].saturating_add(u32::from(pixel[0]));
            sums[1] = sums[1].saturating_add(u32::from(pixel[1]));
            sums[2] = sums[2].saturating_add(u32::from(pixel[2]));
            samples = samples.saturating_add(1);
        }
    });
    cancel.checkpoint()?;
    if samples == 0 {
        return Ok([0, 0, 0, 255]);
    }
    Ok([
        (sums[0] / samples) as u8,
        (sums[1] / samples) as u8,
        (sums[2] / samples) as u8,
        255,
    ])
}

fn smart_censor_background_sample_bounds(
    bounds: PixelBounds,
    source_width: u32,
    source_height: u32,
) -> Vec<PixelBounds> {
    // Sample only the pixels immediately touching the censor. A wider ring can
    // cross into an adjacent label or control and make that unrelated element
    // dominate an otherwise uniform local background.
    let margin = SMART_CENSOR_SAMPLE_MARGIN;
    let expanded_min_x = bounds.min_x.saturating_sub(margin);
    let expanded_min_y = bounds.min_y.saturating_sub(margin);
    let expanded_max_x = bounds.max_x.saturating_add(margin).min(source_width);
    let expanded_max_y = bounds.max_y.saturating_add(margin).min(source_height);
    let mut samples = Vec::with_capacity(4);
    for candidate in [
        PixelBounds {
            min_x: expanded_min_x,
            min_y: expanded_min_y,
            max_x: expanded_max_x,
            max_y: bounds.min_y,
        },
        PixelBounds {
            min_x: expanded_min_x,
            min_y: bounds.max_y,
            max_x: expanded_max_x,
            max_y: expanded_max_y,
        },
        PixelBounds {
            min_x: expanded_min_x,
            min_y: bounds.min_y,
            max_x: bounds.min_x,
            max_y: bounds.max_y,
        },
        PixelBounds {
            min_x: bounds.max_x,
            min_y: bounds.min_y,
            max_x: expanded_max_x,
            max_y: bounds.max_y,
        },
    ] {
        if candidate.min_x < candidate.max_x && candidate.min_y < candidate.max_y {
            samples.push(candidate);
        }
    }
    if samples.is_empty() {
        samples.push(bounds);
    }
    samples
}

fn visit_smart_censor_sample_bounds(
    sample_bounds: &[PixelBounds],
    mut visit: impl FnMut(u32, u32),
) {
    for bounds in sample_bounds {
        visit_smart_censor_samples(*bounds, &mut visit);
    }
}

fn visit_smart_censor_samples(bounds: PixelBounds, visit: &mut impl FnMut(u32, u32)) {
    let width = bounds.max_x - bounds.min_x;
    let height = bounds.max_y - bounds.min_y;
    for row in 0..SMART_CENSOR_SAMPLE_AXIS {
        let y = bounds.min_y
            + ((u64::from(row) * u64::from(height)) / u64::from(SMART_CENSOR_SAMPLE_AXIS)) as u32;
        for column in 0..SMART_CENSOR_SAMPLE_AXIS {
            let x = bounds.min_x
                + ((u64::from(column) * u64::from(width)) / u64::from(SMART_CENSOR_SAMPLE_AXIS))
                    as u32;
            visit(x.min(bounds.max_x - 1), y.min(bounds.max_y - 1));
        }
    }
}

fn smart_censor_color_bin(pixel: [u8; 4]) -> usize {
    (usize::from(pixel[0] >> 4) << 8)
        | (usize::from(pixel[1] >> 4) << 4)
        | usize::from(pixel[2] >> 4)
}

// For an axis-aligned ellipse every scanline contains at most two runs
// of outline and one run of fill. Locate boundaries using the exact same
// pixel-center test as the general affine path.
fn render_ellipse(
    plan: &ExportPlan,
    object: &SceneObject,
    style: &ShapeStyle,
    layer: &mut Raster<'_>,
    bounds: PixelBounds,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let inverse = object.transform.inverse()?;
    let outer = object.local_bounds;
    let inner = inset_rect(
        outer,
        style.stroke_width / object.transform.xx.abs(),
        style.stroke_width / object.transform.yy.abs(),
    );
    let line = color_with_coverage(style.stroke_color, 1.);
    let fill = color_with_coverage(style.fill_color, 1.);
    let global = object.global_bounds();
    let center_x = global.min.x.midpoint(global.max.x);
    let row_width = layer.image.width() as usize;
    let pixels = layer.image.as_rgba_mut().as_chunks_mut::<4>().0;
    for y in bounds.min_y..bounds.max_y {
        cancel.checkpoint()?;
        let local = |x| inverse.transform_point(export_pixel_center(plan, x, y));
        let span = |rect| {
            let inside = |x| point_in_ellipse(local(x), rect);
            let mut left = bounds.min_x;
            let mut right = bounds.max_x;
            while left < right {
                let x = left.midpoint(right);
                if export_pixel_center(plan, x, y).x < center_x && !inside(x) {
                    left = x + 1;
                } else {
                    right = x;
                }
            }
            if left == bounds.max_x || !inside(left) {
                return None;
            }
            let start = left;
            right = bounds.max_x;
            while left < right {
                let x = left.midpoint(right);
                if inside(x) {
                    left = x + 1;
                } else {
                    right = x;
                }
            }
            Some((start, left))
        };
        let Some((l, r)) = span(outer) else {
            continue;
        };
        let row_start = (y - layer.bounds.min_y) as usize * row_width;
        let mut paint = |x0: u32, x1: u32, color: Option<[u8; 4]>| {
            let Some(color) = color else {
                return;
            };
            let index = |x: u32| row_start + (x - layer.bounds.min_x) as usize;
            let run = &mut pixels[index(x0)..index(x1)];
            if color[3] == 255 {
                run.fill(color);
            } else {
                for dst in run {
                    *dst = if dst[3] == 0 {
                        color
                    } else {
                        blend_source_over(*dst, color)
                    };
                }
            }
        };
        if let Some((a, b)) = inner.and_then(span) {
            paint(l, a, line);
            paint(a, b, fill);
            paint(b, r, line);
        } else {
            paint(l, r, line);
        }
    }
    Ok(())
}

fn polygon_color(
    object: &SceneObject,
    style: &ShapeStyle,
    point: Point<Local>,
    points: &[Point<Local>],
) -> Option<[u8; 4]> {
    let stroke = points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .take(points.len())
        .any(|(a, b)| {
            distance_to_segment(
                object.transform.transform_point(point),
                object.transform.transform_point(*a),
                object.transform.transform_point(*b),
            ) <= style.stroke_width / 2.
        });
    if stroke {
        color_with_coverage(style.stroke_color, 1.)
    } else if cookie_cutter_core::shapes::contains(points, point) {
        color_with_coverage(style.fill_color, 1.)
    } else {
        None
    }
}

fn shape_color(
    object: &SceneObject,
    style: &ShapeStyle,
    bounds: Rect<Local>,
    point: Point<Local>,
    ellipse: bool,
) -> Option<[u8; 4]> {
    let scale_x = object
        .transform
        .xx
        .hypot(object.transform.yx)
        .max(f64::EPSILON);
    let scale_y = object
        .transform
        .xy
        .hypot(object.transform.yy)
        .max(f64::EPSILON);
    let corner_x = style.corner_radius / scale_x;
    let corner_y = style.corner_radius / scale_y;
    let inside = if ellipse {
        point_in_ellipse(point, bounds)
    } else {
        point_in_rounded_rect(point, bounds, corner_x, corner_y)
    };
    if !inside {
        return None;
    }
    let inset_x = style.stroke_width.max(0.0) / scale_x;
    let inset_y = style.stroke_width.max(0.0) / scale_y;
    let in_inner = inset_rect(bounds, inset_x, inset_y).is_some_and(|inner| {
        if ellipse {
            point_in_ellipse(point, inner)
        } else {
            point_in_rounded_rect(
                point,
                inner,
                (style.corner_radius - style.stroke_width).max(0.0) / scale_x,
                (style.corner_radius - style.stroke_width).max(0.0) / scale_y,
            )
        }
    });
    if in_inner {
        color_with_coverage(style.fill_color, 1.0)
    } else {
        color_with_coverage(style.stroke_color, 1.0)
    }
}

fn arrow_color(
    object: &SceneObject,
    arrow: &ArrowObject,
    point: Point<cookie_cutter_core::GlobalLogical>,
    polygons: &[Vec<Point<cookie_cutter_core::GlobalLogical>>],
) -> Option<[u8; 4]> {
    polygons
        .iter()
        .any(|poly| cookie_cutter_core::shapes::contains(poly, point))
        .then(|| {
            color_with_coverage(
                cookie_cutter_core::shapes::arrow_color_at(object, arrow, point),
                1.,
            )
        })
        .flatten()
}

fn step_color(
    step: &StepObject,
    geometry: StepGeometry,
    point: Point<Local>,
    text: &FallbackTextLayout,
) -> Option<[u8; 4]> {
    if !geometry.contains(point) {
        return None;
    }
    if geometry.circle_contains(point) && text.pixel_is_set(point) {
        color_with_coverage(step.text_color, 1.0)
    } else {
        color_with_coverage(step.fill_color, 1.0)
    }
}

fn erase_annotations(
    plan: &ExportPlan,
    object: &SceneObject,
    layer: &mut Raster<'_>,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let SceneObjectPayload::Eraser {
        samples,
        width,
        hardness,
    } = &object.payload
    else {
        return Ok(());
    };
    let inverse = object.transform.inverse().map_err(RenderError::Core)?;
    let padding = width * transform_max_scale(object) * plan.export_scale();
    let Some(bounds) = pixel_bounds(plan, object.global_bounds(), padding)
        .and_then(|b| b.intersection(layer.bounds))
    else {
        return Ok(());
    };
    for y in bounds.min_y..bounds.max_y {
        cancel.checkpoint()?;
        for x in bounds.min_x..bounds.max_x {
            let local = inverse.transform_point(export_pixel_center(plan, x, y));
            let coverage =
                stroke_coverage(samples, *width, *hardness, local, cancel)?.clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let Some(mut pixel) = layer.pixel(x, y) else {
                continue;
            };
            pixel[3] = (f64::from(pixel[3]) * (1.0 - coverage)).round() as u8;
            if pixel[3] == 0 {
                pixel = [0; 4];
            }
            layer.set_pixel(x, y, pixel);
        }
    }
    Ok(())
}

fn stroke_coverage(
    samples: &[StrokeSample],
    width: f64,
    hardness: f64,
    point: Point<Local>,
    cancel: &RenderCancellation<'_>,
) -> Result<f64, RenderError> {
    cancel.checkpoint()?;
    if samples.is_empty() {
        return Ok(0.0);
    }
    if samples.len() == 1 {
        let sample = samples[0];
        let radius = width * f64::from(sample.pressure) / 2.0;
        let distance = (point.x - sample.position.x).hypot(point.y - sample.position.y);
        return Ok(radial_coverage(distance, radius, hardness) * f64::from(sample.opacity));
    }
    let mut coverage = 0.0_f64;
    for (index, pair) in samples.windows(2).enumerate() {
        if index % 64 == 0 {
            cancel.checkpoint()?;
        }
        let a = pair[0];
        let b = pair[1];
        // Samples have normalized pressure. No segment outside this box
        // can contribute, even at the maximum brush radius.
        let radius = width * 0.5;
        if point.x < a.position.x.min(b.position.x) - radius
            || point.x > a.position.x.max(b.position.x) + radius
            || point.y < a.position.y.min(b.position.y) - radius
            || point.y > a.position.y.max(b.position.y) + radius
        {
            continue;
        }
        let (distance, t) = distance_and_t_to_segment(point, a.position, b.position);
        let pressure = f64::from(a.pressure) + (f64::from(b.pressure) - f64::from(a.pressure)) * t;
        let opacity = f64::from(a.opacity) + (f64::from(b.opacity) - f64::from(a.opacity)) * t;
        coverage =
            coverage.max(radial_coverage(distance, width * pressure / 2.0, hardness) * opacity);
        if coverage >= 1.0 {
            break;
        }
    }
    Ok(coverage)
}

fn radial_coverage(distance: f64, radius: f64, hardness: f64) -> f64 {
    if radius <= 0.0 || distance >= radius {
        return 0.0;
    }
    let inner = radius * hardness.clamp(0.0, 1.0);
    if distance <= inner || inner >= radius {
        1.0
    } else {
        ((radius - distance) / (radius - inner)).clamp(0.0, 1.0)
    }
}

pub(crate) fn annotation_padding(payload: &SceneObjectPayload) -> f64 {
    match payload {
        SceneObjectPayload::Pencil(PencilObject { width, cap, .. }) => {
            width * if *cap == CapStyle::Square { 1.0 } else { 0.5 }
        }
        SceneObjectPayload::Brush(BrushObject { size, .. }) => size / 2.0,
        SceneObjectPayload::Rectangle(style) | SceneObjectPayload::Ellipse(style) => {
            style.stroke_width / 2.0
        }
        SceneObjectPayload::Arrow(arrow) => arrow
            .head_size
            .max(arrow.end_head_size.unwrap_or(arrow.head_size))
            .max(arrow.stroke_width)
            .max(arrow.end_stroke_width),
        _ => 0.0,
    }
}

fn point_in_ellipse(point: Point<Local>, bounds: Rect<Local>) -> bool {
    let rx = bounds.width() / 2.0;
    let ry = bounds.height() / 2.0;
    if rx <= 0.0 || ry <= 0.0 {
        return false;
    }
    let cx = bounds.min.x.midpoint(bounds.max.x);
    let cy = bounds.min.y.midpoint(bounds.max.y);
    ((point.x - cx) / rx).powi(2) + ((point.y - cy) / ry).powi(2) <= 1.0
}

fn point_in_rounded_rect(
    point: Point<Local>,
    bounds: Rect<Local>,
    radius_x: f64,
    radius_y: f64,
) -> bool {
    if !bounds.contains(point) {
        return false;
    }
    let radius_x = radius_x.max(0.0).min(bounds.width() / 2.0);
    let radius_y = radius_y.max(0.0).min(bounds.height() / 2.0);
    if radius_x <= 0.0 || radius_y <= 0.0 {
        return true;
    }
    let nearest_x = point
        .x
        .clamp(bounds.min.x + radius_x, bounds.max.x - radius_x);
    let nearest_y = point
        .y
        .clamp(bounds.min.y + radius_y, bounds.max.y - radius_y);
    ((point.x - nearest_x) / radius_x).powi(2) + ((point.y - nearest_y) / radius_y).powi(2) <= 1.0
}

fn inset_rect(bounds: Rect<Local>, amount_x: f64, amount_y: f64) -> Option<Rect<Local>> {
    Rect::from_min_max(
        Point::new(bounds.min.x + amount_x, bounds.min.y + amount_y),
        Point::new(bounds.max.x - amount_x, bounds.max.y - amount_y),
    )
    .ok()
    .filter(|rect| !rect.is_empty())
}

fn distance_to_segment<S: cookie_cutter_core::geometry::CoordinateSpace>(
    point: Point<S>,
    start: Point<S>,
    end: Point<S>,
) -> f64 {
    distance_and_t_to_segment(point, start, end).0
}

fn distance_and_t_to_segment<S: cookie_cutter_core::geometry::CoordinateSpace>(
    point: Point<S>,
    start: Point<S>,
    end: Point<S>,
) -> (f64, f64) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length_squared = dx.mul_add(dx, dy * dy);
    if length_squared <= f64::EPSILON {
        return ((point.x - start.x).hypot(point.y - start.y), 0.0);
    }
    let t =
        (((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared).clamp(0.0, 1.0);
    let nearest_x = dx.mul_add(t, start.x);
    let nearest_y = dy.mul_add(t, start.y);
    ((point.x - nearest_x).hypot(point.y - nearest_y), t)
}

fn color_with_coverage(color: Rgba, coverage: f64) -> Option<[u8; 4]> {
    let alpha = (f64::from(color.alpha) * coverage.clamp(0.0, 1.0) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    if alpha == 0 {
        return None;
    }
    Some([
        normalized_channel(color.red),
        normalized_channel(color.green),
        normalized_channel(color.blue),
        alpha,
    ])
}

fn normalized_channel(channel: f32) -> u8 {
    (f64::from(channel) * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use cookie_cutter_core::{Affine, SceneObject};

    use super::*;

    #[test]
    fn anisotropic_rectangle_resize_keeps_uniform_global_stroke_width() {
        let style = ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: Rgba::RED,
            stroke_width: 2.0,
            fill_color: Rgba::WHITE,
            corner_radius: 0.0,
        };
        let bounds = Rect::from_xywh(0.0, 0.0, 10.0, 20.0).unwrap();
        let object = SceneObject::new(
            Affine::new(4.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            bounds,
            SceneObjectPayload::Rectangle(style.clone()),
        )
        .unwrap();

        let stroke = color_with_coverage(style.stroke_color, 1.0);
        let fill = color_with_coverage(style.fill_color, 1.0);
        assert_eq!(
            shape_color(&object, &style, bounds, Point::new(0.4, 10.0), false),
            stroke
        );
        assert_eq!(
            shape_color(&object, &style, bounds, Point::new(0.6, 10.0), false),
            fill
        );
        assert_eq!(
            shape_color(&object, &style, bounds, Point::new(5.0, 1.5), false),
            stroke
        );
        assert_eq!(
            shape_color(&object, &style, bounds, Point::new(5.0, 2.5), false),
            fill
        );
    }

    #[test]
    fn ellipse_spans_match_the_general_transform_at_clipped_edges() {
        use cookie_cutter_core::{Config, ExportPlanner, OutputSnapshot};
        let screen = Rect::from_xywh(-18., -12., 92., 58.).unwrap();
        let output = OutputSnapshot::new(
            "test",
            screen,
            115,
            73,
            cookie_cutter_core::OutputTransform::default(),
            150,
            cookie_cutter_core::ColorDescription::default(),
        )
        .unwrap();
        let plan = ExportPlanner::new(&Config::default().limits)
            .plan(
                &[cookie_cutter_core::CaptureRegion::new(screen).unwrap()],
                &[output],
            )
            .unwrap();
        let cancel = RenderCancellation::new(&crate::reference::NEVER_CANCELLED);
        let local = Rect::from_xywh(-2.5, 1.5, 46.75, 28.25).unwrap();
        for (sx, sy, x, y) in [
            (1., 1., 0., 0.),
            (0.2, 0.03, 30.25, 12.5),
            (-1.75, 1.75, 57.5, -8.5),
            (1.5, -1.5, -8.25, 33.25),
        ] {
            for thickness in [0.25, 3.5, 32.] {
                let style = ShapeStyle {
                    shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                    sides: 5.,
                    stroke_width: thickness,
                    stroke_color: Rgba::RED,
                    fill_color: Rgba {
                        alpha: 0.6,
                        ..Rgba::WHITE
                    },
                    corner_radius: 0.,
                };
                let o = SceneObject::new(
                    Affine::new(sx, 0., 0., sy, x, y),
                    local,
                    SceneObjectPayload::Ellipse(style.clone()),
                )
                .unwrap();
                for rect in [
                    PixelBounds::full(&plan),
                    PixelBounds {
                        min_x: 32,
                        min_y: 11,
                        max_x: 55,
                        max_y: 48,
                    },
                ] {
                    let mut image = Image::transparent(rect.width(), rect.height()).unwrap();
                    let mut layer = Raster {
                        image: &mut image,
                        bounds: rect,
                    };
                    render_ellipse(&plan, &o, &style, &mut layer, rect, &cancel).unwrap();
                    let inverse = o.transform.inverse().unwrap();
                    for row in rect.min_y..rect.max_y {
                        for col in rect.min_x..rect.max_x {
                            let p = inverse.transform_point(export_pixel_center(&plan, col, row));
                            let expected =
                                shape_color(&o, &style, local, p, true).unwrap_or_default();
                            assert_eq!(
                                layer.pixel(col, row),
                                Some(expected),
                                "scale {sx} {sy}, point {col} {row}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn step_marker_is_circular() {
        let bounds = Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap();
        let step = StepObject {
            profile: 0,
            start: None,
            label: 1,
            fill_color: Rgba::RED,
            text_color: Rgba::WHITE,
        };
        let text = FallbackTextLayout::centered("1", bounds, 11.0);

        assert_eq!(
            step_color(
                &step,
                StepGeometry::new(bounds, step.start),
                Point::new(0.25, 0.25),
                &text
            ),
            None
        );
        assert_eq!(
            step_color(
                &step,
                StepGeometry::new(bounds, step.start),
                Point::new(10.0, 1.0),
                &text
            ),
            color_with_coverage(step.fill_color, 1.0)
        );
    }
}
