#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use cookie_cutter_core::{
    Affine, CapturePixels, EditorDocument, ExportPlan, GlobalLogical, Point, Rect, SceneObject,
};

use crate::reference::RenderCancellation;
use crate::{CapturedOutput, Image, RenderError};

pub(crate) fn render(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    document: &EditorDocument,
    maximum_text_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    let mut result = render_screenshot_base(plan, captures, document, cancel)?;
    composite_annotations(
        plan,
        document,
        &mut result,
        maximum_text_raster_bytes,
        cancel,
    )?;
    reapply_export_mask(plan, &mut result, cancel)?;
    Ok(result)
}

/// An ordinary Windows editing session already owns a single virtual-desktop
/// image in native pixels. Only bypass atlas creation when the coordinate
/// transform is an exact translation, there is no crop or mask, and no
/// effects need to sample a flattened backing image.
#[cfg(any(windows, test))]
pub(crate) fn can_render_direct(
    plan: &ExportPlan,
    capture: &CapturedOutput,
    document: &EditorDocument,
) -> bool {
    use cookie_cutter_core::scene::SceneObjectPayload;
    is_native_capture(plan, capture)
        && document
            .scene_objects
            .iter()
            .filter(|o| o.visible)
            .all(|o| {
                matches!(
                    o.payload,
                    SceneObjectPayload::Pencil(_)
                        | SceneObjectPayload::Brush(_)
                        | SceneObjectPayload::Rectangle(_)
                        | SceneObjectPayload::Ellipse(_)
                        | SceneObjectPayload::Arrow(_)
                        | SceneObjectPayload::Step(_)
                        | SceneObjectPayload::Text(_)
                        | SceneObjectPayload::Eraser { .. }
                        | SceneObjectPayload::SmartCensor
                )
            })
}

#[cfg(any(windows, test))]
pub(crate) fn render_direct(
    plan: &ExportPlan,
    capture: &CapturedOutput,
    document: &EditorDocument,
    maximum_text_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    validate_inputs(plan, std::slice::from_ref(capture), document, cancel)?;
    let mut result = capture.image.clone();
    if !result.known_opaque() {
        // Imported images can have hidden RGB. Clear it before any smart
        // censor sampling, exactly as in the general atlas path.
        zero_transparent_rgb(&mut result, cancel)?;
    }
    composite_annotations(
        plan,
        document,
        &mut result,
        maximum_text_raster_bytes,
        cancel,
    )?;
    Ok(result)
}

/// Renders the captured screenshot and all base effects, before annotations.
/// Preview presenters use this same path so clear regions cannot reveal pixels
/// beneath a flattened privacy effect.
///
/// # Errors
/// Returns validation, image footprint, or cooperative cancellation errors.
pub fn render_screenshot_base_cancellable(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    document: &EditorDocument,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Image, RenderError> {
    let cancel = RenderCancellation::new(cancel);
    let mut result = render_screenshot_base(plan, captures, document, &cancel)?;
    reapply_export_mask(plan, &mut result, &cancel)?;
    Ok(result)
}

fn render_screenshot_base(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    document: &EditorDocument,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    let mut result = render_filtered_base(plan, captures, document, cancel)?;
    super::spotlight::apply(plan, document, &mut result, cancel)?;
    Ok(result)
}

pub(crate) fn render_filtered_base(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    document: &EditorDocument,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    cancel.checkpoint()?;
    validate_inputs(plan, captures, document, cancel)?;

    let transforms = prepare_capture_transforms(captures, cancel)?;
    let mut result = compose_capture_atlas(plan, captures, &transforms, cancel)?;
    drop(transforms);
    // Within each pass every effect samples the same immutable atlas. Commit
    // the strong pass before ordinary effects can sample redacted pixels.
    for strong in [true, false] {
        let bounds = document
            .scene_objects
            .iter()
            .filter(|o| {
                o.visible
                    && if strong {
                        crate::preview::strong(o)
                    } else {
                        crate::preview::ordinary(o)
                    }
            })
            .filter_map(|o| pixel_bounds(plan, o.global_bounds(), 1.0))
            .reduce(PixelBounds::union);
        let Some(bounds) = bounds else { continue };
        let mut patch = Image::transparent(bounds.width(), bounds.height())?;
        crate::preview::copy_rect(
            &result,
            [bounds.min_x, bounds.min_y],
            &mut patch,
            [0, 0],
            bounds.width(),
            bounds.height(),
        );
        let mut target = Raster {
            image: &mut patch,
            bounds,
        };
        if strong {
            super::effects::apply_strong_effects(plan, document, &result, &mut target, cancel)?;
        } else {
            super::effects::apply_ordinary_effects(plan, document, &result, &mut target, cancel)?;
        }
        bounds.blit(&patch, &mut result)?;
    }
    Ok(result)
}

pub(crate) fn validate_inputs(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    document: &EditorDocument,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    if plan.width != plan.mask.width() || plan.height != plan.mask.height() {
        return Err(RenderError::PlanMaskDimensions {
            plan_width: plan.width,
            plan_height: plan.height,
            mask_width: plan.mask.width(),
            mask_height: plan.mask.height(),
        });
    }
    if plan.export_scale_120 == 0 {
        return Err(RenderError::InvalidPlan("export scale must be non-zero"));
    }
    for capture in captures {
        cancel.checkpoint()?;
        capture.snapshot.validate().map_err(RenderError::Core)?;
        let expected_width = capture.snapshot.physical_size.width as u32;
        let expected_height = capture.snapshot.physical_size.height as u32;
        if capture.image.width() != expected_width || capture.image.height() != expected_height {
            return Err(RenderError::CaptureDimensions {
                output: capture.snapshot.stable_id.clone(),
                expected_width,
                expected_height,
                actual_width: capture.image.width(),
                actual_height: capture.image.height(),
            });
        }
    }
    for object in &document.scene_objects {
        cancel.checkpoint()?;
        object.validate(usize::MAX).map_err(RenderError::Core)?;
    }
    Ok(())
}

fn prepare_capture_transforms(
    captures: &[CapturedOutput],
    cancel: &RenderCancellation<'_>,
) -> Result<Vec<Affine<GlobalLogical, CapturePixels>>, RenderError> {
    let mut prepared = Vec::with_capacity(captures.len());
    for capture in captures {
        cancel.checkpoint()?;
        prepared.push(
            capture
                .snapshot
                .global_to_capture()
                .map_err(RenderError::Core)?,
        );
    }
    Ok(prepared)
}

// Integral translations allow exact row copies. Keep coordinates within
// i32 so pixel centers and subtraction are exactly representable in f64.
fn aligned_capture(capture: &CapturedOutput) -> bool {
    let rect = capture.snapshot.logical_rect;
    let origin = rect.min;
    origin == Point::new(f64::from(origin.x as i32), f64::from(origin.y as i32))
        && rect.max
            == Point::new(
                origin.x + f64::from(capture.image.width()),
                origin.y + f64::from(capture.image.height()),
            )
        && capture.snapshot.capture_to_global == Affine::new(1., 0., 0., 1., origin.x, origin.y)
}

fn copy_aligned_atlas(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    result: &mut Image,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    // The first matching output wins, including transparent pixels.
    for capture in captures.iter().rev() {
        let rect = capture.snapshot.logical_rect;
        let Some(bounds) = pixel_bounds(plan, rect, 0.) else {
            continue;
        };
        let sx = (plan.bounds_eps.min_x + i64::from(bounds.min_x) - rect.min.x as i64) as u32;
        let sy = (plan.bounds_eps.min_y + i64::from(bounds.min_y) - rect.min.y as i64) as u32;
        for row in 0..bounds.height() {
            cancel.checkpoint()?;
            crate::preview::copy_rect(
                &capture.image,
                [sx, sy + row],
                result,
                [bounds.min_x, bounds.min_y + row],
                bounds.width(),
                1,
            );
        }
    }
    // Effects must never sample masked-out or hidden RGB. Partial coverage
    // is applied once, after annotations, just as in the general sampler.
    let mut mask = plan.mask.as_bytes().iter().copied();
    for row in result
        .as_rgba_mut()
        .as_chunks_mut::<4>()
        .0
        .chunks_exact_mut(plan.width as usize)
    {
        cancel.checkpoint()?;
        for pixel in row {
            if mask.next().unwrap_or(0) == 0 || pixel[3] == 0 {
                *pixel = [0; 4];
            }
        }
    }
    Ok(())
}

fn compose_capture_atlas(
    plan: &ExportPlan,
    captures: &[CapturedOutput],
    transforms: &[Affine<GlobalLogical, CapturePixels>],
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    debug_assert_eq!(captures.len(), transforms.len());
    let mut result = Image::transparent(plan.width, plan.height)?;
    if plan.export_scale_120 == 120
        && i32::try_from(plan.bounds_eps.min_x).is_ok()
        && i32::try_from(plan.bounds_eps.min_y).is_ok()
        && captures.iter().all(aligned_capture)
    {
        copy_aligned_atlas(plan, captures, &mut result, cancel)?;
        return Ok(result);
    }
    for y in 0..plan.height {
        cancel.checkpoint()?;
        for x in 0..plan.width {
            if plan.mask.value(x, y) == Some(0) {
                continue;
            }
            let global = export_pixel_center(plan, x, y);
            for (capture, global_to_capture) in captures.iter().zip(transforms) {
                cancel.checkpoint()?;
                if !capture.snapshot.logical_rect.contains(global) {
                    continue;
                }
                let point = global_to_capture.transform_point(global);
                let Some((capture_x, capture_y)) =
                    nearest_capture_texel(&capture.image, point.x, point.y)
                else {
                    break;
                };
                let Some(raw_pixel) = capture.image.pixel(capture_x, capture_y) else {
                    break;
                };
                result.set_pixel(x, y, raw_pixel);
                break;
            }
        }
    }
    zero_transparent_rgb(&mut result, cancel)?;
    Ok(result)
}

fn nearest_capture_texel(image: &Image, x: f64, y: f64) -> Option<(u32, u32)> {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
        return None;
    }
    let x = x.floor();
    let y = y.floor();
    if x >= f64::from(image.width()) || y >= f64::from(image.height()) {
        return None;
    }
    Some((x as u32, y as u32))
}

fn composite_annotations(
    plan: &ExportPlan,
    document: &EditorDocument,
    result: &mut Image,
    maximum_text_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    // Erasers only remove existing ink. They cannot enlarge the layer.
    let bounds = document
        .scene_objects
        .iter()
        .filter(|o| {
            o.visible
                && !crate::preview::filter(o)
                && !matches!(
                    o.payload,
                    cookie_cutter_core::scene::SceneObjectPayload::Eraser { .. }
                )
        })
        .filter_map(|o| super::annotations::annotation_bounds(plan, o))
        .reduce(PixelBounds::union);
    if let Some(bounds) = bounds {
        let layer = super::annotations::render_annotation_window(
            plan,
            document,
            result,
            maximum_text_raster_bytes,
            cancel,
            bounds,
        )?;
        composite_at(
            result,
            &layer,
            bounds.min_x as usize,
            bounds.min_y as usize,
            cancel,
        )?;
    }
    Ok(())
}

pub(crate) fn composite_image(
    destination: &mut Image,
    source: &Image,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    if (source.width(), source.height()) != (destination.width(), destination.height()) {
        return Err(RenderError::InvalidPlan("mismatched composite buffers"));
    }
    composite_at(destination, source, 0, 0, cancel)
}

fn composite_at(
    destination: &mut Image,
    source: &Image,
    x: usize,
    y: usize,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let stride = destination.width() as usize;
    let width = source.width() as usize;
    let dest = destination.as_rgba_mut().as_chunks_mut::<4>().0;
    let src = source.as_rgba().as_chunks::<4>().0;
    for (row, overlay) in dest
        .chunks_exact_mut(stride)
        .skip(y)
        .zip(src.chunks_exact(width))
    {
        cancel.checkpoint()?;
        for (base, ink) in row[x..].iter_mut().zip(overlay) {
            match ink[3] {
                0 => {}
                255 => *base = *ink,
                _ => *base = blend_source_over(*base, *ink),
            }
        }
    }
    Ok(())
}

pub(crate) fn blend_source_over(destination: [u8; 4], source: [u8; 4]) -> [u8; 4] {
    let source_alpha = u32::from(source[3]);
    let destination_alpha = u32::from(destination[3]);
    let inverse = 255 - source_alpha;
    let alpha_numerator = source_alpha * 255 + destination_alpha * inverse;
    if alpha_numerator == 0 {
        return [0; 4];
    }
    let mut result = [0_u8; 4];
    for channel in 0..3 {
        let numerator = u32::from(source[channel]) * source_alpha * 255
            + u32::from(destination[channel]) * destination_alpha * inverse;
        result[channel] = ((numerator + alpha_numerator / 2) / alpha_numerator).min(255) as u8;
    }
    result[3] = ((alpha_numerator + 127) / 255).min(255) as u8;
    result
}

fn reapply_export_mask(
    plan: &ExportPlan,
    image: &mut Image,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let mut mask = plan.mask.as_bytes().iter().copied();
    for row in image
        .as_rgba_mut()
        .as_chunks_mut::<4>()
        .0
        .chunks_exact_mut(plan.width as usize)
    {
        cancel.checkpoint()?;
        for pixel in row {
            let coverage = mask.next().unwrap_or(0);
            if coverage != 255 {
                pixel[3] = ((u16::from(pixel[3]) * u16::from(coverage) + 127) / 255) as u8;
            }
            if pixel[3] == 0 {
                *pixel = [0; 4];
            }
        }
    }
    Ok(())
}

pub(crate) fn zero_transparent_rgb(
    image: &mut Image,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let row_bytes = usize::try_from(image.width())
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or(RenderError::InvalidPlan("image row length overflow"))?;
    for row in image.as_rgba_mut().chunks_exact_mut(row_bytes) {
        cancel.checkpoint()?;
        for pixel in row.chunks_exact_mut(4) {
            if pixel[3] == 0 {
                pixel[..3].fill(0);
            }
        }
    }
    Ok(())
}

/// Half-open bounds in export pixels, relative to the top left of the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelBounds {
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
    pub max_y: u32,
}

impl PixelBounds {
    pub(crate) fn full(plan: &ExportPlan) -> Self {
        Self {
            min_x: 0,
            min_y: 0,
            max_x: plan.width,
            max_y: plan.height,
        }
    }

    #[must_use]
    pub fn width(self) -> u32 {
        self.max_x.saturating_sub(self.min_x)
    }

    #[must_use]
    pub fn height(self) -> u32 {
        self.max_y.saturating_sub(self.min_y)
    }

    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let clipped = Self {
            min_x: self.min_x.max(other.min_x),
            min_y: self.min_y.max(other.min_y),
            max_x: self.max_x.min(other.max_x),
            max_y: self.max_y.min(other.max_y),
        };
        (clipped.width() > 0 && clipped.height() > 0).then_some(clipped)
    }
}

/// A destination window. Keep sampling, transforms and pixelation phase in
/// full image coordinates, even when only a few rows need repainting.
pub(crate) struct Raster<'a> {
    pub(crate) image: &'a mut Image,
    pub(crate) bounds: PixelBounds,
}

impl Raster<'_> {
    pub(crate) fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        self.image
            .pixel(x - self.bounds.min_x, y - self.bounds.min_y)
    }

    pub(crate) fn set_pixel(&mut self, x: u32, y: u32, pixel: [u8; 4]) {
        self.image
            .set_pixel(x - self.bounds.min_x, y - self.bounds.min_y, pixel);
    }
}

pub(crate) fn pixel_bounds(
    plan: &ExportPlan,
    rect: Rect<GlobalLogical>,
    padding_pixels: f64,
) -> Option<PixelBounds> {
    let (min_x, min_y, max_x, max_y) = unclamped_pixel_bounds(plan, rect);
    let padding = ceil_i64(padding_pixels.max(0.0));
    clamp_integer_bounds(
        min_x.saturating_sub(padding),
        min_y.saturating_sub(padding),
        max_x.saturating_add(padding),
        max_y.saturating_add(padding),
        plan.width,
        plan.height,
    )
}

pub(crate) fn unclamped_pixel_bounds(
    plan: &ExportPlan,
    rect: Rect<GlobalLogical>,
) -> (i64, i64, i64, i64) {
    let scale = plan.export_scale();
    (
        floor_i64(rect.min.x * scale).saturating_sub(plan.bounds_eps.min_x),
        floor_i64(rect.min.y * scale).saturating_sub(plan.bounds_eps.min_y),
        ceil_i64(rect.max.x * scale).saturating_sub(plan.bounds_eps.min_x),
        ceil_i64(rect.max.y * scale).saturating_sub(plan.bounds_eps.min_y),
    )
}

fn clamp_integer_bounds(
    min_x: i64,
    min_y: i64,
    max_x: i64,
    max_y: i64,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let min_x = min_x.clamp(0, i64::from(width));
    let min_y = min_y.clamp(0, i64::from(height));
    let max_x = max_x.clamp(0, i64::from(width));
    let max_y = max_y.clamp(0, i64::from(height));
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    Some(PixelBounds {
        min_x: min_x as u32,
        min_y: min_y as u32,
        max_x: max_x as u32,
        max_y: max_y as u32,
    })
}

pub(crate) fn export_pixel_center(plan: &ExportPlan, x: u32, y: u32) -> Point<GlobalLogical> {
    let scale = plan.export_scale();
    Point::new(
        (plan.bounds_eps.min_x as f64 + f64::from(x) + 0.5) / scale,
        (plan.bounds_eps.min_y as f64 + f64::from(y) + 0.5) / scale,
    )
}

pub(crate) fn floor_i64(value: f64) -> i64 {
    value.floor() as i64
}

fn ceil_i64(value: f64) -> i64 {
    value.ceil() as i64
}

pub(crate) fn transform_max_scale(object: &SceneObject) -> f64 {
    object
        .transform
        .xx
        .hypot(object.transform.yx)
        .max(object.transform.xy.hypot(object.transform.yy))
}

pub(crate) fn is_native_capture(plan: &ExportPlan, capture: &CapturedOutput) -> bool {
    let origin = Point::new(plan.bounds_eps.min_x as f64, plan.bounds_eps.min_y as f64);
    let rect = capture.snapshot.logical_rect;
    plan.export_scale_120 == 120
        && plan.width == capture.image.width()
        && plan.height == capture.image.height()
        && origin == rect.min
        && rect.max
            == Point::new(
                origin.x + f64::from(plan.width),
                origin.y + f64::from(plan.height),
            )
        && capture.snapshot.capture_to_global == Affine::new(1., 0., 0., 1., origin.x, origin.y)
        && plan.mask.as_bytes().len() as u64 == plan.pixel_count()
        && plan.mask.as_bytes().iter().all(|m| *m == 255)
}
